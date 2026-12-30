mod docker_subsystem;
mod file_ops;
mod runtime;
mod tailscale_subsystem;
mod wire;

use std::net::IpAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

#[cfg(test)]
use futures_util::SinkExt;
use futures_util::StreamExt;
use rand::Rng;
use serverbee_common::protocol::{AgentMessage, ServerMessage, UpgradeStage};
use serverbee_common::types::NetworkInterface;
use sysinfo::Networks;
use tokio::sync::mpsc;
use tokio::time::interval;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

use runtime::ConnectionRuntime;
use wire::{send_frame_with_timeout, send_msg_with_timeout};

use crate::capability_grants::CapabilityAuthority;
use crate::collector::Collector;
use crate::config::AgentConfig;
use crate::firewall::FirewallManager;
use crate::firewall::nft::CliNftExecutor;
use crate::register;
use crate::terminal::TerminalEvent;

const MAX_BACKOFF_SECS: u64 = 30;
const JITTER_FACTOR: f64 = 0.2;
const CLEAN_DISCONNECT_MIN_JITTER_SECS: f64 = 1.0;
const CLEAN_DISCONNECT_MAX_JITTER_SECS: f64 = 8.0;
const MAX_REREGISTER_ATTEMPTS: u32 = 3;

const WS_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const WS_WELCOME_TIMEOUT: Duration = Duration::from_secs(15);
const WS_PING_INTERVAL: Duration = Duration::from_secs(10);
const WS_READ_TIMEOUT: Duration = Duration::from_secs(25);
const MIN_FIRST_REPORT_DELAY: Duration = Duration::from_millis(200);
const INITIAL_PROBE_GRACE: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug)]
struct WsTimeouts {
    connect: Duration,
    welcome: Duration,
    write: Duration,
    ping_interval: Duration,
    read_timeout: Duration,
}

impl Default for WsTimeouts {
    fn default() -> Self {
        Self {
            connect: WS_CONNECT_TIMEOUT,
            welcome: WS_WELCOME_TIMEOUT,
            write: wire::WS_WRITE_TIMEOUT,
            ping_interval: WS_PING_INTERVAL,
            read_timeout: WS_READ_TIMEOUT,
        }
    }
}

pub struct Reporter {
    config: AgentConfig,
    capabilities: Arc<CapabilityAuthority>,
    firewall_manager: Arc<FirewallManager>,
    collector: Arc<Mutex<Collector>>,
    ws_timeouts: WsTimeouts,
    #[cfg(test)]
    test_terminal_shell: Option<crate::terminal::TerminalTestShell>,
}

impl Reporter {
    pub fn new(config: AgentConfig, capabilities: Arc<CapabilityAuthority>) -> Self {
        let firewall_manager = Arc::new(FirewallManager::new(Arc::new(CliNftExecutor)));
        let collector = Arc::new(Mutex::new(Collector::new(
            config.collector.enable_temperature,
            config.collector.enable_gpu,
            config.collector.exclude_tailscale_traffic,
        )));
        Self {
            config,
            capabilities,
            firewall_manager,
            collector,
            ws_timeouts: WsTimeouts::default(),
            #[cfg(test)]
            test_terminal_shell: None,
        }
    }

    pub async fn run_with_external(
        &mut self,
        mut external_rx: Option<mpsc::Receiver<AgentMessage>>,
    ) {
        let mut backoff_secs: u64 = 1;
        let mut reregister_attempts: u32 = 0;

        loop {
            let clean_disconnect = match self.connect_and_report(&mut external_rx).await {
                Ok(()) => {
                    tracing::info!("Connection closed normally, reconnecting...");
                    backoff_secs = 1;
                    reregister_attempts = 0;
                    true
                }
                Err(e) => {
                    if should_refresh_registration(&self.config, &e) {
                        if reregister_attempts >= MAX_REREGISTER_ATTEMPTS {
                            tracing::error!(
                                "Agent token rejected {reregister_attempts} times consecutively, \
                                 giving up re-registration. Check server URL and ensure the WebSocket \
                                 endpoint preserves the Authorization header."
                            );
                        } else {
                            reregister_attempts += 1;
                            tracing::warn!(
                                "Stored agent token was rejected, attempting re-registration \
                                 ({reregister_attempts}/{MAX_REREGISTER_ATTEMPTS})"
                            );

                            match register::register_agent(&mut self.config).await {
                                Ok(register::RegistrationOutcome::Confirmed { server_id }) => {
                                    tracing::info!(
                                        "Re-registration successful for server {server_id}"
                                    );
                                }
                                Ok(register::RegistrationOutcome::Ambiguous) => tracing::warn!(
                                    "Re-registration response was ambiguous; the next WebSocket \
                                     attempt will verify the staged token"
                                ),
                                Err(register_err) => {
                                    tracing::error!("Re-registration failed: {register_err}");
                                }
                            }
                        }
                    } else {
                        reregister_attempts = 0;
                    }

                    tracing::error!("Connection error: {e}");
                    false
                }
            };

            let jitter = if clean_disconnect {
                clean_disconnect_jitter()
            } else {
                apply_jitter(backoff_secs)
            };
            tracing::info!("Reconnecting in {jitter:.1}s...");
            tokio::time::sleep(Duration::from_secs_f64(jitter)).await;

            if !clean_disconnect {
                backoff_secs = (backoff_secs * 2).min(MAX_BACKOFF_SECS);
            }
        }
    }

    async fn connect_and_report(
        &mut self,
        external_rx: &mut Option<mpsc::Receiver<AgentMessage>>,
    ) -> anyhow::Result<()> {
        use serverbee_common::constants::*;

        tracing::info!("Connecting to {}...", build_ws_url(&self.config)?);

        // The process-wide authority already folds active temporary grants
        // into the effective caps, so the first SystemInfo reflects grants
        // that survived a restart.
        let capabilities = Arc::clone(&self.capabilities);
        let effective_caps = capabilities.effective();
        let initial_temporary = capabilities.active_grants();

        let ws_timeouts = self.ws_timeouts;
        let request = build_ws_request(&self.config)?;
        let (ws_stream, _response) =
            tokio::time::timeout(ws_timeouts.connect, connect_async(request))
                .await
                .map_err(|_| {
                    anyhow::anyhow!(
                        "WebSocket connect timed out after {}ms",
                        ws_timeouts.connect.as_millis()
                    )
                })??;
        tracing::info!("WebSocket connected");

        let (mut write, mut read) = ws_stream.split();

        // Wait for Welcome message (bounded so a silent server never hangs forever)
        let mut capability_event_ack = false;
        let mut capability_destination = None;
        let welcome_frame = tokio::time::timeout(ws_timeouts.welcome, read.next())
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "Timed out waiting for Welcome message after {}ms",
                    ws_timeouts.welcome.as_millis()
                )
            })?;
        let report_interval = match welcome_frame {
            Some(Ok(Message::Text(text))) => {
                let msg: ServerMessage = serde_json::from_str(&text)?;
                match msg {
                    ServerMessage::Welcome {
                        server_id,
                        report_interval,
                        capability_event_ack: supports_event_ack,
                        ..
                    } => {
                        capability_event_ack = supports_event_ack;
                        use sha2::{Digest, Sha256};
                        let deployment =
                            hex::encode(Sha256::digest(self.config.server_url.as_bytes()));
                        capability_destination = Some(format!("{deployment}:{server_id}"));
                        // Journal availability gates event delivery, not monitoring
                        // or locally authorized command/terminal duties. The retry
                        // tick persists the owned destination before sending events.
                        // The server-advertised `capabilities` field is
                        // intentionally ignored: capabilities are agent-owned
                        // and already loaded into `capabilities` above. The
                        // agent enforces purely on its local policy.
                        // Stable installer acceptance contract. Keep this prefix in sync
                        // with deploy/install.sh::wait_for_agent_install.
                        tracing::info!(
                            "Welcome from server {server_id}, interval={report_interval}s"
                        );
                        report_interval
                    }
                    other => {
                        tracing::warn!("Expected Welcome, got: {other:?}");
                        DEFAULT_REPORT_INTERVAL
                    }
                }
            }
            Some(Ok(other)) => {
                tracing::warn!("Expected text Welcome message, got: {other:?}");
                DEFAULT_REPORT_INTERVAL
            }
            Some(Err(e)) => return Err(e.into()),
            None => anyhow::bail!("Connection closed before Welcome"),
        };

        // Connection-scoped command runtime: owns every manager and channel
        // the server-message dispatcher drives. Start optional host subsystem
        // probes (Docker, Tailscale) immediately so they overlap with
        // `system_info()` + interface IP scanning, then wait up to a short
        // bounded grace window before sending `SystemInfo`. Healthy hosts
        // advertise their features directly in `SystemInfo` (no `[]` flicker
        // and no Docker viewer stream drop on reconnect), while slow/hanging
        // sockets stay bounded and promote asynchronously via `FeaturesUpdate`.
        let (mut runtime, mut events) = ConnectionRuntime::new(
            &self.config,
            Arc::clone(&capabilities),
            Arc::clone(&self.firewall_manager),
        );
        #[cfg(test)]
        if let Some(shell) = self.test_terminal_shell.clone() {
            runtime.terminal_manager.set_test_shell(shell);
        }
        runtime.start_initial_probes();

        let collector = Arc::clone(&self.collector);
        let info = {
            let c = Arc::clone(&collector);
            tokio::task::spawn_blocking(move || {
                c.lock()
                    .map(|guard| guard.system_info())
                    .map_err(|_| anyhow::anyhow!("collector lock poisoned"))
            })
            .await??
        };
        let initial_ips = collect_interface_ips();
        // Synchronous interface-only scan — never blocks the startup path.
        // The background `spawn_external_ip_refresh` (after cmd_result_tx
        // is wired up below) will emit a follow-up IpChanged once the
        // public IP is discovered.
        let (initial_ipv4, initial_ipv6) = derive_interface_ips(&initial_ips);
        // Feed the agent's primary IP into the firewall guardrail before
        // any blocklist push can arrive. Background discovery may refine
        // this shortly.
        if let Some(ip) = primary_external_ip(initial_ipv4.as_deref(), initial_ipv6.as_deref()) {
            self.firewall_manager.set_external_ip(Some(ip)).await;
        }
        let post_sysinfo_messages = runtime.await_initial_probes(INITIAL_PROBE_GRACE).await;
        let features = runtime.features();
        let info_msg = AgentMessage::SystemInfo {
            msg_id: uuid::Uuid::new_v4().to_string(),
            info: serverbee_common::types::SystemInfo {
                protocol_version: PROTOCOL_VERSION,
                features,
                ipv4: initial_ipv4.clone(),
                ipv6: initial_ipv6.clone(),
                ..info
            },
            agent_local_capabilities: Some(effective_caps),
            temporary: initial_temporary.clone(),
        };
        send_msg_with_timeout(&mut write, &info_msg, ws_timeouts.write).await?;
        tracing::info!("Sent SystemInfo");

        for msg in post_sysinfo_messages {
            send_msg_with_timeout(&mut write, &msg, ws_timeouts.write).await?;
            tracing::debug!("Sent post-SystemInfo subsystem status");
        }

        match crate::upgrade::commit_startup_trial() {
            Ok(true) => tracing::info!("Agent upgrade entered startup stability window"),
            Ok(false) => {}
            Err(error) => {
                tracing::error!("Failed to commit Agent upgrade startup health check: {error}");
            }
        }

        match crate::upgrade::read_recovery_report() {
            Ok(Some(recovery)) => {
                let message = AgentMessage::UpgradeResult {
                    msg_id: uuid::Uuid::new_v4().to_string(),
                    job_id: recovery.job_id,
                    target_version: recovery.target_version,
                    stage: UpgradeStage::Restarting,
                    error: recovery.error,
                    backup_path: None,
                };
                send_msg_with_timeout(&mut write, &message, ws_timeouts.write).await?;
                crate::upgrade::acknowledge_recovery_report()?;
                tracing::warn!("Reported automatic Agent upgrade rollback to the Server");
            }
            Ok(None) => {}
            Err(error) => tracing::error!("Failed to read Agent upgrade recovery report: {error}"),
        }

        // Seed the checker with the interface-derived public IP so the very first
        // run has a non-empty egress_ip even on stable VPS deployments where the
        // external IP never "changes" (i.e. IpChanged is never emitted because
        // spawn_external_ip_refresh confirms the same IP as the baseline).
        // Mirror the ipv4.or(ipv6) preference used in the IpChanged interception
        // arm of the select! loop below.
        {
            use serverbee_common::constants::CAP_IP_QUALITY;
            if capabilities.has(CAP_IP_QUALITY) {
                let seed_ip = initial_ipv4.clone().or_else(|| initial_ipv6.clone());
                // Only seed when we have a non-empty interface-derived IP.
                // If neither is available the checker stays at None and will be
                // populated by IpChanged from spawn_external_ip_refresh.
                if seed_ip.is_some() {
                    runtime.unlock_checker.notify_ip_changed(seed_ip);
                }
            }
        }

        // Outbound channel for background command results; also feeds the
        // fire-and-forget IP refresh tasks below.
        let cmd_result_tx = runtime.cmd_result_tx.clone();

        // Capability transitions from the process-wide authority: each one is
        // forwarded to the server as CapabilitiesChanged, after reconciling
        // in-flight work owned by this connection.
        let mut transition_rx = capabilities.subscribe_transitions();

        // Fire-and-forget: refine the just-sent SystemInfo IPs with an
        // externally-observed public IP. If discovery yields something
        // different, an IpChanged is emitted via cmd_result_tx and forwarded
        // by the main select! loop below. Startup is never blocked on
        // potentially-slow public IP services.
        spawn_external_ip_refresh(
            self.config.ip_change.external_ip_urls.clone(),
            initial_ips.clone(),
            initial_ipv4,
            initial_ipv6,
            cmd_result_tx.clone(),
            Arc::clone(&self.firewall_manager),
        );

        // IP change detection setup
        let ip_change_enabled = self.config.ip_change.enabled;
        let mut ip_check_interval =
            interval(Duration::from_secs(self.config.ip_change.interval_secs));
        ip_check_interval.tick().await; // consume immediate tick
        let mut cached_ips = if ip_change_enabled {
            initial_ips
        } else {
            Vec::new()
        };
        let ip_external_urls = self.config.ip_change.external_ip_urls.clone();

        // Main loop: emit the first metric report as soon as >=200ms has elapsed
        // since Collector's baseline sample (satisfying sysinfo's CPU delta window)
        // instead of discarding tick 0 and idling for a full report_interval.
        let report_period = Duration::from_secs(report_interval.max(1) as u64);
        let elapsed_since_last_sample = collector
            .lock()
            .map(|guard| guard.elapsed_since_last_sample())
            .unwrap_or(Duration::ZERO);
        let initial_report_delay = MIN_FIRST_REPORT_DELAY.saturating_sub(elapsed_since_last_sample);
        let mut report_interval = tokio::time::interval_at(
            tokio::time::Instant::now() + initial_report_delay,
            report_period,
        );
        report_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        // Periodic WebSocket client Ping + read-activity watchdog so blackholed
        // or half-open server connections are detected and reconnected promptly.
        let mut ws_ping_interval = tokio::time::interval_at(
            tokio::time::Instant::now() + ws_timeouts.ping_interval,
            ws_timeouts.ping_interval,
        );
        ws_ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let read_deadline =
            tokio::time::sleep_until(tokio::time::Instant::now() + ws_timeouts.read_timeout);
        tokio::pin!(read_deadline);

        let mut capability_retry = interval(Duration::from_secs(3));
        let mut capability_event_inflight = None;
        let mut collect_task: Option<
            tokio::task::JoinHandle<Option<serverbee_common::types::SystemReport>>,
        > = None;
        loop {
            tokio::select! {
                _ = ws_ping_interval.tick() => {
                    send_frame_with_timeout(
                        &mut write,
                        Message::Ping(Vec::new().into()),
                        ws_timeouts.write,
                    )
                    .await?;
                    tracing::debug!("Sent WebSocket heartbeat Ping");
                }
                _ = &mut read_deadline => {
                    anyhow::bail!(
                        "WebSocket read activity timed out after {}ms without server frames",
                        ws_timeouts.read_timeout.as_millis()
                    );
                }
                _ = capability_retry.tick() => {
                    let Some(destination) = capability_destination.as_deref() else { continue; };
                    if let Err(error) = capabilities.bind_destination(destination) {
                        tracing::warn!(error = %error, "Capability destination remains pending; retrying");
                        continue;
                    }
                    if !capability_event_ack {
                        if let Err(error) = capabilities.discard_legacy_events() {
                            tracing::warn!(error = %error, "Legacy capability journal cleanup remains pending");
                        }
                        continue;
                    }
                    let pending = match capabilities.pending_events() {
                        Ok(events) => events,
                        Err(error) => {
                            tracing::warn!(error = %error, "Capability journal remains pending; retrying");
                            continue;
                        }
                    };
                    if let Some(event) = pending.first() {
                        let message = AgentMessage::CapabilitiesChanged {
                            msg_id: event.msg_id.clone(), occurred_at: Some(event.occurred_at),
                            capabilities: capabilities.effective(), temporary: capabilities.active_grants(),
                            changes: event.changes.clone(),
                        };
                        send_msg_with_timeout(&mut write, &message, ws_timeouts.write).await?;
                        capability_event_inflight = Some(event.msg_id.clone());
                    }
                }
                _ = report_interval.tick() => {
                    if collect_task.is_none() {
                        let c = Arc::clone(&collector);
                        collect_task = Some(tokio::task::spawn_blocking(move || {
                            c.lock().ok().map(|mut guard| guard.collect())
                        }));
                    }
                }
                joined = async {
                    match collect_task.as_mut() {
                        Some(handle) => handle.await,
                        None => std::future::pending().await,
                    }
                } => {
                    collect_task = None;
                    match joined {
                        Ok(Some(report)) => {
                            let msg = AgentMessage::Report(report);
                            send_msg_with_timeout(&mut write, &msg, ws_timeouts.write).await?;
                            tracing::debug!("Sent report");
                        }
                        Ok(None) => {
                            tracing::warn!("Collector lock poisoned; skipping report");
                        }
                        Err(e) => {
                            tracing::warn!("Collector blocking task failed: {e}");
                        }
                    }
                }
                Some(ping_result) = events.ping_rx.recv() => {
                    let msg = AgentMessage::PingResult(ping_result);
                    send_msg_with_timeout(&mut write, &msg, ws_timeouts.write).await?;
                    tracing::debug!("Sent PingResult");
                }
                Some(cmd_msg) = events.cmd_result_rx.recv() => {
                    // Intercept IpChanged to notify the UnlockChecker before forwarding.
                    if let AgentMessage::IpChanged { ref ipv4, ref ipv6, .. } = cmd_msg {
                        use serverbee_common::constants::CAP_IP_QUALITY;
                        if capabilities.has(CAP_IP_QUALITY) {
                            // Prefer IPv4 egress; fall back to IPv6.
                            let new_ip = ipv4.clone().or_else(|| ipv6.clone());
                            runtime.unlock_checker.notify_ip_changed(new_ip);
                        }
                    }
                    send_msg_with_timeout(&mut write, &cmd_msg, ws_timeouts.write).await?;
                    tracing::debug!("Sent background command result");
                }
                transition = transition_rx.recv() => {
                    match transition {
                        Ok(t) => {
                            // Reconcile in-flight work before announcing: a
                            // revoked or expired capability must tear down live
                            // PTY sessions and file transfers, not just block
                            // new ones.
                            if !has_capability(t.effective, CAP_TERMINAL) {
                                for session_id in runtime.terminal_manager.close_all() {
                                    let msg = AgentMessage::TerminalError {
                                        session_id,
                                        error: "Terminal capability revoked or expired".to_string(),
                                    };
                                    send_msg_with_timeout(&mut write, &msg, ws_timeouts.write).await?;
                                }
                            }
                            if !has_capability(t.effective, CAP_FILE) {
                                let cancelled = runtime.file_manager.cancel_all_transfers();
                                for transfer_id in cancelled.downloads {
                                    let msg = AgentMessage::FileDownloadError {
                                        transfer_id,
                                        error: "File capability revoked or expired".to_string(),
                                    };
                                    send_msg_with_timeout(&mut write, &msg, ws_timeouts.write).await?;
                                }
                                for transfer_id in cancelled.uploads {
                                    let msg = AgentMessage::FileUploadError {
                                        transfer_id,
                                        error: "File capability revoked or expired".to_string(),
                                    };
                                    send_msg_with_timeout(&mut write, &msg, ws_timeouts.write).await?;
                                }
                            }
                            if !capability_event_ack {
                                let msg = AgentMessage::CapabilitiesChanged {
                                    occurred_at: None,
                                    msg_id: uuid::Uuid::new_v4().to_string(),
                                    capabilities: t.effective,
                                    temporary: t.temporary,
                                    changes: t.changes,
                                };
                                send_msg_with_timeout(&mut write, &msg, ws_timeouts.write).await?;
                                if let Err(error) = capabilities.discard_legacy_events() {
                                    tracing::warn!(error = %error, "Legacy capability journal cleanup remains pending");
                                }
                                tracing::debug!("Sent CapabilitiesChanged");
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                            // The durable journal retains lagged events. The
                            // legacy server still receives a current snapshot.
                            tracing::warn!("capability transitions lagged by {n}; resyncing");
                            let effective = capabilities.effective();
                            if !has_capability(effective, CAP_TERMINAL) {
                                for session_id in runtime.terminal_manager.close_all() {
                                    let msg = AgentMessage::TerminalError {
                                        session_id,
                                        error: "Terminal capability revoked or expired".to_string(),
                                    };
                                    send_msg_with_timeout(&mut write, &msg, ws_timeouts.write).await?;
                                }
                            }
                            if !has_capability(effective, CAP_FILE) {
                                let cancelled = runtime.file_manager.cancel_all_transfers();
                                for transfer_id in cancelled.downloads {
                                    let msg = AgentMessage::FileDownloadError {
                                        transfer_id,
                                        error: "File capability revoked or expired".to_string(),
                                    };
                                    send_msg_with_timeout(&mut write, &msg, ws_timeouts.write).await?;
                                }
                                for transfer_id in cancelled.uploads {
                                    let msg = AgentMessage::FileUploadError {
                                        transfer_id,
                                        error: "File capability revoked or expired".to_string(),
                                    };
                                    send_msg_with_timeout(&mut write, &msg, ws_timeouts.write).await?;
                                }
                            }
                            let msg = AgentMessage::CapabilitiesChanged {
                                occurred_at: None,
                                msg_id: uuid::Uuid::new_v4().to_string(),
                                capabilities: effective,
                                temporary: capabilities.active_grants(),
                                changes: Vec::new(),
                            };
                            send_msg_with_timeout(&mut write, &msg, ws_timeouts.write).await?;
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                            // The authority lives as long as the process; a
                            // closed channel means shutdown is underway.
                            return Ok(());
                        }
                    }
                }
                Some(run_result) = events.unlock_result_rx.recv() => {
                    let msg = AgentMessage::UnlockResults {
                        egress_ip: run_result.egress_ip,
                        results: run_result.results,
                        checked_at: run_result.checked_at,
                    };
                    send_msg_with_timeout(&mut write, &msg, ws_timeouts.write).await?;
                    tracing::debug!("Sent UnlockResults");
                }
                Some(external_msg) = async {
                    match external_rx.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending::<Option<AgentMessage>>().await,
                    }
                } => {
                    send_msg_with_timeout(&mut write, &external_msg, ws_timeouts.write).await?;
                    tracing::debug!("Sent external agent message");
                }
                Some(term_event) = events.term_rx.recv() => {
                    let msg = match term_event {
                        TerminalEvent::Output { session_id, data } => {
                            AgentMessage::TerminalOutput { session_id, data }
                        }
                        TerminalEvent::Started { session_id } => {
                            AgentMessage::TerminalStarted { session_id }
                        }
                        TerminalEvent::Error { session_id, error } => {
                            AgentMessage::TerminalError { session_id, error }
                        }
                        TerminalEvent::Exited { session_id } => {
                            runtime.terminal_manager.close(&session_id);
                            AgentMessage::TerminalError {
                                session_id,
                                error: "Session exited".to_string(),
                            }
                        }
                    };
                    send_msg_with_timeout(&mut write, &msg, ws_timeouts.write).await?;
                }
                Some(first_result) = events.network_probe_rx.recv() => {
                    let mut results = vec![first_result];
                    // Drain any additional results that arrived at the same time
                    while let Ok(additional) = events.network_probe_rx.try_recv() {
                        results.push(additional);
                    }
                    let count = results.len();
                    let msg = AgentMessage::NetworkProbeResults { results };
                    send_msg_with_timeout(&mut write, &msg, ws_timeouts.write).await?;
                    tracing::debug!("Sent NetworkProbeResults ({count} results)");
                }
                Some(file_event) = events.file_rx.recv() => {
                    let is_error = matches!(
                        file_event,
                        crate::file_manager::FileEvent::DownloadError { .. }
                    );
                    if !capabilities.has(CAP_FILE) && !is_error {
                        tracing::debug!(
                            "Dropping buffered file download event after CAP_FILE revocation"
                        );
                        continue;
                    }
                    let msg: AgentMessage = file_event.into();
                    send_msg_with_timeout(&mut write, &msg, ws_timeouts.write).await?;
                    tracing::debug!("Sent file event");
                }
                // Docker messages from DockerManager background tasks
                Some(docker_msg) = events.docker_rx.recv() => {
                    send_msg_with_timeout(&mut write, &docker_msg, ws_timeouts.write).await?;
                    tracing::debug!("Sent Docker message");
                }
                docker_event = runtime.docker.next_event() => {
                    match docker_event {
                        docker_subsystem::DockerEvent::Tick(tick) => {
                            runtime.docker.start_background_tick(tick);
                        }
                        docker_subsystem::DockerEvent::Background(docker_bg) => {
                            if let Some(msg) = runtime.on_docker_background_result(docker_bg) {
                                send_msg_with_timeout(&mut write, &msg, ws_timeouts.write).await?;
                            }
                        }
                    }
                }
                ts_event = runtime.tailscale.next_event() => {
                    match ts_event {
                        tailscale_subsystem::TailscaleEvent::Tick(tick) => {
                            runtime.tailscale.start_background_tick(tick);
                        }
                        tailscale_subsystem::TailscaleEvent::ProbeResult(tick, ts_res) => {
                            for msg in runtime.on_tailscale_probe_result(tick, *ts_res) {
                                send_msg_with_timeout(&mut write, &msg, ws_timeouts.write).await?;
                            }
                        }
                    }
                }
                _ = ip_check_interval.tick(), if ip_change_enabled => {
                    let new_ips = collect_interface_ips();
                    if new_ips != cached_ips {
                        tracing::info!("IP change detected (interface delta)");
                        let (old_v4, old_v6) = derive_interface_ips(&cached_ips);
                        cached_ips = new_ips.clone();
                        spawn_external_ip_refresh(
                            ip_external_urls.clone(),
                            new_ips,
                            old_v4,
                            old_v6,
                            cmd_result_tx.clone(),
                            Arc::clone(&self.firewall_manager),
                        );
                    }
                }
                server_msg = read.next() => {
                    match server_msg {
                        Some(Ok(frame)) => {
                            read_deadline
                                .as_mut()
                                .reset(tokio::time::Instant::now() + ws_timeouts.read_timeout);
                            match frame {
                                Message::Text(text) => {
                                    let msg: ServerMessage = match serde_json::from_str(&text) {
                                        Ok(m) => m,
                                        Err(e) => {
                                            tracing::warn!("Failed to parse server message: {e}");
                                            continue;
                                        }
                                    };
                                    if capability_event_ack
                                        && let ServerMessage::Ack { ref msg_id } = msg
                                        && capability_event_inflight.as_deref() == Some(msg_id.as_str())
                                    {
                                        match capabilities.acknowledge_event(msg_id) {
                                            Ok(()) => capability_event_inflight = None,
                                            Err(error) => tracing::warn!(
                                                error = %error,
                                                "Capability Ack persistence remains pending; retrying"
                                            ),
                                        }
                                    }
                                    runtime.handle_parsed_server_message(msg, &mut write).await?;
                                }
                                Message::Close(_) => {
                                    tracing::info!("Server closed connection");
                                    return Ok(());
                                }
                                Message::Ping(data) => {
                                    send_frame_with_timeout(
                                        &mut write,
                                        Message::Pong(data),
                                        ws_timeouts.write,
                                    )
                                    .await?;
                                }
                                _ => {}
                            }
                        }
                        Some(Err(e)) => {
                            tracing::error!("WebSocket error: {e}");
                            return Err(e.into());
                        }
                        None => {
                            tracing::info!("WebSocket stream ended");
                            return Ok(());
                        }
                    }
                }
            }
        }
    }
}

fn build_ws_url(config: &AgentConfig) -> anyhow::Result<String> {
    let base = config.server_url.trim_end_matches('/');
    let ws_base = if base.starts_with("https://") {
        base.replacen("https://", "wss://", 1)
    } else if base.starts_with("http://") {
        base.replacen("http://", "ws://", 1)
    } else {
        format!("ws://{base}")
    };
    Ok(format!("{ws_base}/api/agent/ws"))
}

fn build_ws_request(
    config: &AgentConfig,
) -> anyhow::Result<tokio_tungstenite::tungstenite::http::Request<()>> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::http::header::AUTHORIZATION;

    let mut request = build_ws_url(config)?.into_client_request()?;
    request
        .headers_mut()
        .insert(AUTHORIZATION, format!("Bearer {}", config.token).parse()?);
    Ok(request)
}

fn should_refresh_registration(config: &AgentConfig, error: &anyhow::Error) -> bool {
    !config.enrollment_code.is_empty()
        && matches!(
            error.downcast_ref::<tokio_tungstenite::tungstenite::Error>(),
            Some(tokio_tungstenite::tungstenite::Error::Http(response)) if response.status().as_u16() == 401
        )
}

fn apply_jitter(base_secs: u64) -> f64 {
    let base = base_secs as f64;
    let jitter_range = base * JITTER_FACTOR;
    let mut rng = rand::thread_rng();
    let jitter: f64 = rng.gen_range(-jitter_range..=jitter_range);
    (base + jitter).max(0.5)
}

fn clean_disconnect_jitter() -> f64 {
    let mut rng = rand::thread_rng();
    rng.gen_range(CLEAN_DISCONNECT_MIN_JITTER_SECS..=CLEAN_DISCONNECT_MAX_JITTER_SECS)
}

/// Collect IP addresses from all network interfaces using sysinfo.
fn collect_interface_ips() -> Vec<NetworkInterface> {
    let networks = Networks::new_with_refreshed_list();
    let mut interfaces = Vec::new();

    for (name, data) in networks.iter() {
        let mut ipv4 = Vec::new();
        let mut ipv6 = Vec::new();
        for ip_net in data.ip_networks() {
            match ip_net.addr {
                IpAddr::V4(v4) => ipv4.push(v4.to_string()),
                IpAddr::V6(v6) => ipv6.push(v6.to_string()),
            }
        }
        if !ipv4.is_empty() || !ipv6.is_empty() {
            interfaces.push(NetworkInterface {
                name: name.to_string(),
                ipv4,
                ipv6,
            });
        }
    }

    // Sort for stable comparison
    interfaces.sort_by(|a, b| a.name.cmp(&b.name));
    interfaces
}

/// Convert the primary IPv4/IPv6 strings emitted by `derive_primary_ips` into
/// a single parsed `IpAddr`, preferring IPv4 (matches the server-side guardrail
/// convention). Returns `None` when both inputs are missing or unparseable.
fn primary_external_ip(ipv4: Option<&str>, ipv6: Option<&str>) -> Option<IpAddr> {
    if let Some(s) = ipv4
        && let Ok(ip) = s.parse::<IpAddr>()
    {
        return Some(ip);
    }
    if let Some(s) = ipv6
        && let Ok(ip) = s.parse::<IpAddr>()
    {
        return Some(ip);
    }
    None
}

fn is_private_ipv4_str(s: &str) -> bool {
    s.parse::<std::net::Ipv4Addr>()
        .map(|v4| {
            v4.is_private()
                || v4.is_link_local()
                || v4.is_loopback()
                || serverbee_common::tailscale_types::is_cgnat_ipv4(v4)
        })
        .unwrap_or(false)
}

fn is_private_ipv6_str(s: &str) -> bool {
    s.parse::<std::net::Ipv6Addr>()
        .map(|v6| {
            let seg = v6.segments();
            // Unique local fc00::/7, link-local fe80::/10, loopback ::1
            (seg[0] & 0xfe00) == 0xfc00 || (seg[0] & 0xffc0) == 0xfe80 || v6.is_loopback()
        })
        .unwrap_or(false)
}

/// Pure interface-list scan. Synchronous and fast — never touches the network.
/// Prefers the first public (routable) address; falls back to RFC1918 LAN
/// addresses ahead of RFC 6598 CGNAT (`tailscale0`) and loopback so Tailscale
/// virtual IPs never pollute `public_ipv4` or shadow a real LAN address, while
/// still reporting CGNAT when no other address exists.
fn derive_interface_ips(interfaces: &[NetworkInterface]) -> (Option<String>, Option<String>) {
    let mut public_ipv4: Option<String> = None;
    let mut rfc1918_ipv4: Option<String> = None;
    let mut link_local_ipv4: Option<String> = None;
    let mut cgnat_ipv4: Option<String> = None;
    let mut loopback_ipv4: Option<String> = None;
    let mut public_ipv6: Option<String> = None;
    let mut private_ipv6: Option<String> = None;
    let mut tailscale_ipv6: Option<String> = None;

    for iface in interfaces {
        for ip in &iface.ipv4 {
            if !is_private_ipv4_str(ip) {
                if public_ipv4.is_none() {
                    public_ipv4 = Some(ip.clone());
                }
            } else if let Ok(v4) = ip.parse::<std::net::Ipv4Addr>() {
                if v4.is_private() {
                    if rfc1918_ipv4.is_none() {
                        rfc1918_ipv4 = Some(ip.clone());
                    }
                } else if v4.is_link_local() {
                    if link_local_ipv4.is_none() {
                        link_local_ipv4 = Some(ip.clone());
                    }
                } else if serverbee_common::tailscale_types::is_cgnat_ipv4(v4) {
                    if cgnat_ipv4.is_none() {
                        cgnat_ipv4 = Some(ip.clone());
                    }
                } else if loopback_ipv4.is_none() {
                    loopback_ipv4 = Some(ip.clone());
                }
            }
        }
        for ip in &iface.ipv6 {
            if is_private_ipv6_str(ip) {
                let is_ts_v6 = ip
                    .parse::<std::net::Ipv6Addr>()
                    .map(serverbee_common::tailscale_types::is_tailscale_ipv6)
                    .unwrap_or(false);
                if is_ts_v6 {
                    if tailscale_ipv6.is_none() {
                        tailscale_ipv6 = Some(ip.clone());
                    }
                } else if private_ipv6.is_none() {
                    private_ipv6 = Some(ip.clone());
                }
            } else if public_ipv6.is_none() {
                public_ipv6 = Some(ip.clone());
            }
        }
        if public_ipv4.is_some() && public_ipv6.is_some() {
            break;
        }
    }

    (
        public_ipv4
            .or(rfc1918_ipv4)
            .or(link_local_ipv4)
            .or(cgnat_ipv4)
            .or(loopback_ipv4),
        public_ipv6.or(private_ipv6).or(tailscale_ipv6),
    )
}

/// Overlay an externally-observed IP on top of interface-derived primaries.
/// Replaces whichever stack the external IP belongs to.
fn apply_external_ip(
    ipv4: Option<String>,
    ipv6: Option<String>,
    external: Option<String>,
) -> (Option<String>, Option<String>) {
    match external {
        Some(ext) if ext.contains(':') => (ipv4, Some(ext)),
        Some(ext) => (Some(ext), ipv6),
        None => (ipv4, ipv6),
    }
}

/// Discover the agent's public IP in the background and emit an
/// `IpChanged` message via `cmd_result_tx` when the merged result differs
/// from `baseline_*`. Fire-and-forget; the WS hot path is never blocked.
fn spawn_external_ip_refresh(
    urls: Vec<String>,
    interfaces: Vec<NetworkInterface>,
    baseline_ipv4: Option<String>,
    baseline_ipv6: Option<String>,
    cmd_result_tx: mpsc::Sender<AgentMessage>,
    firewall_manager: Arc<FirewallManager>,
) {
    tokio::spawn(async move {
        let (iface_v4, iface_v6) = derive_interface_ips(&interfaces);
        let external = if urls.is_empty() {
            None
        } else {
            match fetch_external_ip(&urls).await {
                Ok(ip) => Some(ip),
                Err(e) => {
                    tracing::debug!("External IP discovery failed: {e}");
                    None
                }
            }
        };
        let (new_v4, new_v6) = apply_external_ip(iface_v4, iface_v6, external);
        if new_v4 == baseline_ipv4 && new_v6 == baseline_ipv6 {
            return;
        }
        tracing::info!(
            "IP refresh: ipv4 {:?} -> {:?}, ipv6 {:?} -> {:?}",
            baseline_ipv4,
            new_v4,
            baseline_ipv6,
            new_v6
        );
        if let Some(ip) = primary_external_ip(new_v4.as_deref(), new_v6.as_deref()) {
            firewall_manager.set_external_ip(Some(ip)).await;
        }
        let msg = AgentMessage::IpChanged {
            ipv4: new_v4,
            ipv6: new_v6,
            interfaces,
        };
        if cmd_result_tx.send(msg).await.is_err() {
            tracing::debug!("IpChanged emission dropped: channel closed");
        }
    });
}

/// Fetch external IP address from a single remote service.
/// Limits response to 256 bytes via streaming to prevent memory exhaustion
/// even when the server omits Content-Length.
fn external_ip_client() -> anyhow::Result<&'static reqwest::Client> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
                .map_err(|e| e.to_string())
        })
        .as_ref()
        .map_err(|e| anyhow::anyhow!("{e}"))
}

async fn fetch_external_ip_once(url: &str) -> anyhow::Result<String> {
    const MAX_IP_RESPONSE: usize = 256;

    let client = external_ip_client()?;
    let mut resp = client.get(url).send().await?;

    // Early reject if Content-Length declares a large body
    if let Some(len) = resp.content_length()
        && len > MAX_IP_RESPONSE as u64
    {
        anyhow::bail!("External IP response too large: {len} bytes");
    }

    // Stream chunks with a hard cap to prevent OOM from chunked/streaming responses
    let mut buf = Vec::with_capacity(MAX_IP_RESPONSE);
    while let Some(chunk) = resp.chunk().await? {
        if buf.len() + chunk.len() > MAX_IP_RESPONSE {
            anyhow::bail!(
                "External IP response too large: exceeded {} bytes",
                MAX_IP_RESPONSE
            );
        }
        buf.extend_from_slice(&chunk);
    }

    let ip = String::from_utf8_lossy(&buf).trim().to_string();
    // Validate before returning so a misbehaving endpoint can't poison the
    // primary IP with HTML / garbage.
    if ip.parse::<std::net::IpAddr>().is_err() {
        anyhow::bail!("External IP response is not a valid IP: {ip:?}");
    }
    Ok(ip)
}

/// Try each URL in order; return the first successful, validated response.
async fn fetch_external_ip(urls: &[String]) -> anyhow::Result<String> {
    if urls.is_empty() {
        anyhow::bail!("No external IP URLs configured");
    }
    let mut last_err: Option<anyhow::Error> = None;
    for url in urls {
        match fetch_external_ip_once(url).await {
            Ok(ip) => return Ok(ip),
            Err(e) => {
                tracing::debug!("External IP query to {url} failed: {e}");
                last_err = Some(e);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("All external IP services failed")))
}

async fn emit_upgrade_progress(
    tx: &mpsc::Sender<AgentMessage>,
    job_id: Option<String>,
    version: &str,
    stage: UpgradeStage,
) {
    let message = AgentMessage::UpgradeProgress {
        msg_id: uuid::Uuid::new_v4().to_string(),
        job_id,
        target_version: version.to_string(),
        stage,
    };

    if tx.send(message).await.is_err() {
        tracing::warn!("Failed to emit upgrade progress: channel closed");
    }
}

async fn emit_upgrade_failure(
    tx: &mpsc::Sender<AgentMessage>,
    job_id: Option<String>,
    version: String,
    stage: UpgradeStage,
    error: String,
    backup_path: Option<String>,
) {
    let message = AgentMessage::UpgradeResult {
        msg_id: uuid::Uuid::new_v4().to_string(),
        job_id,
        target_version: version,
        stage,
        error,
        backup_path,
    };

    if tx.send(message).await.is_err() {
        tracing::warn!("Failed to emit upgrade failure: channel closed");
    }
}

/// Pinned-source 升级:Server 仅提供 version;来源由本地 upgrade 配置决定。
async fn perform_upgrade(
    version: &str,
    upgrade_cfg: &crate::config::UpgradeConfig,
    job_id: Option<String>,
    tx: mpsc::Sender<AgentMessage>,
) -> anyhow::Result<()> {
    use crate::upgrade::{
        build_upgrade_client, checksum_for, current_asset_name, derive_urls, ensure_upgrade,
        normalize_spki_pin,
    };
    use sha2::{Digest, Sha256};
    use tokio::io::AsyncWriteExt;

    macro_rules! fail {
        ($stage:expr, $msg:expr) => {{
            let msg: String = $msg;
            emit_upgrade_failure(
                &tx,
                job_id.clone(),
                version.to_string(),
                $stage,
                msg.clone(),
                None,
            )
            .await;
            anyhow::bail!(msg);
        }};
    }

    emit_upgrade_progress(&tx, job_id.clone(), version, UpgradeStage::Downloading).await;

    // 1. 防降级
    let current = serverbee_common::constants::VERSION;
    if let Err(e) = ensure_upgrade(current, version) {
        fail!(UpgradeStage::Downloading, format!("anti-downgrade: {e}"));
    }

    // 2. SPKI pin 规范化(启动时已 fail-fast 校验过格式,这里再防御性规范化一次)
    let spki = match normalize_spki_pin(&upgrade_cfg.release_cert_spki_sha256) {
        Ok(v) => v,
        Err(e) => fail!(UpgradeStage::Downloading, format!("invalid SPKI pin: {e}")),
    };

    // 3. 推导 URL(忽略 Server 的 download_url/sha256)
    let (binary_url, checksums_url) = match derive_urls(&upgrade_cfg.release_repo_url, version) {
        Ok(v) => v,
        Err(e) => fail!(UpgradeStage::Downloading, format!("derive url: {e}")),
    };

    // 4. 专用 client
    let client = match build_upgrade_client(spki.as_deref()) {
        Ok(c) => c,
        Err(e) => fail!(UpgradeStage::Downloading, format!("tls client: {e}")),
    };

    tracing::info!("Downloading agent v{version} from pinned source {binary_url}");

    // 5. 拉 sha256sums.txt
    let checksums = match client.get(&checksums_url).send().await {
        Ok(r) if r.status().is_success() => match r.text().await {
            Ok(t) => t,
            Err(e) => fail!(UpgradeStage::Downloading, format!("read checksums: {e}")),
        },
        Ok(r) => fail!(
            UpgradeStage::Downloading,
            format!("checksums HTTP {}", r.status())
        ),
        Err(e) => fail!(UpgradeStage::Downloading, format!("fetch checksums: {e}")),
    };
    let asset = current_asset_name();
    let want_hash = match checksum_for(&checksums, asset) {
        Ok(h) => h,
        Err(e) => fail!(UpgradeStage::Verifying, format!("parse checksums: {e}")),
    };

    let current_exe = std::env::current_exe()?;
    let tmp_path = current_exe.with_extension("new");

    let mut resp = match client.get(&binary_url).send().await {
        Ok(r) if r.status().is_success() => r,
        Ok(r) => fail!(
            UpgradeStage::Downloading,
            format!("binary HTTP {}", r.status())
        ),
        Err(e) => fail!(UpgradeStage::Downloading, format!("fetch binary: {e}")),
    };

    match tokio::fs::remove_file(&tmp_path).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => fail!(
            UpgradeStage::Downloading,
            format!("stage candidate: {error}")
        ),
    }

    let mut file = match tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .await
    {
        Ok(f) => f,
        Err(error) => fail!(
            UpgradeStage::Downloading,
            format!("stage candidate: {error}")
        ),
    };

    let mut hasher = Sha256::new();
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                hasher.update(&chunk);
                if let Err(error) = file.write_all(&chunk).await {
                    drop(file);
                    let _ = tokio::fs::remove_file(&tmp_path).await;
                    fail!(UpgradeStage::Downloading, format!("write binary: {error}"));
                }
            }
            Ok(None) => break,
            Err(e) => {
                drop(file);
                let _ = tokio::fs::remove_file(&tmp_path).await;
                fail!(UpgradeStage::Downloading, format!("read binary: {e}"));
            }
        }
    }

    if let Err(error) = file.sync_all().await {
        drop(file);
        let _ = tokio::fs::remove_file(&tmp_path).await;
        fail!(UpgradeStage::Downloading, format!("sync binary: {error}"));
    }
    drop(file);

    emit_upgrade_progress(&tx, job_id.clone(), version, UpgradeStage::Verifying).await;

    let actual = format!("{:x}", hasher.finalize());
    if actual != want_hash {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        fail!(
            UpgradeStage::Verifying,
            format!("checksum mismatch: expected {want_hash}, got {actual}")
        );
    }
    tracing::info!("Checksum verified against pinned sha256sums.txt");

    emit_upgrade_progress(&tx, job_id.clone(), version, UpgradeStage::PreFlight).await;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(error) =
            tokio::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o755)).await
        {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            fail!(UpgradeStage::PreFlight, format!("stage candidate: {error}"));
        }
    }
    if let Err(error) = crate::upgrade::verify_candidate_version(&tmp_path, version).await {
        let _ = std::fs::remove_file(&tmp_path);
        fail!(
            UpgradeStage::PreFlight,
            format!("candidate preflight: {error}")
        );
    }

    emit_upgrade_progress(&tx, job_id.clone(), version, UpgradeStage::Installing).await;
    let backup_path =
        match crate::upgrade::install_candidate(&current_exe, &tmp_path, version, job_id.clone()) {
            Ok(path) => path,
            Err(error) => {
                let _ = std::fs::remove_file(&tmp_path);
                fail!(UpgradeStage::Installing, format!("install: {error}"));
            }
        };

    tracing::info!(
        "Agent binary replaced transactionally; backup stored at {}",
        backup_path.display()
    );
    emit_upgrade_progress(&tx, job_id.clone(), version, UpgradeStage::Restarting).await;

    // Installed services already have a restart supervisor. Exiting lets it
    // start exactly one candidate process instead of racing a manually spawned
    // child against systemd/OpenRC.
    if crate::upgrade::is_supervised() {
        std::process::exit(0);
    }

    let args: Vec<String> = std::env::args().collect();
    let mut cmd = tokio::process::Command::new(&current_exe);
    cmd.env(crate::upgrade::PARENT_WATCHDOG_ENV, "1")
        .kill_on_drop(true);
    if args.len() > 1 {
        cmd.args(&args[1..]);
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(spawn_error) => {
            return rollback_and_restart_candidate(
                &current_exe,
                &backup_path,
                &tx,
                job_id,
                version,
                format!("candidate launch failed: {spawn_error}"),
            )
            .await;
        }
    };

    let started = tokio::time::Instant::now();
    loop {
        match crate::upgrade::trial_is_active(&current_exe) {
            Ok(false) => std::process::exit(0),
            Ok(true) => {}
            Err(error) => {
                tracing::warn!("Failed to inspect child Agent upgrade health state: {error}");
            }
        }

        match child.try_wait() {
            Ok(Some(status)) => {
                return rollback_and_restart_candidate(
                    &current_exe,
                    &backup_path,
                    &tx,
                    job_id,
                    version,
                    format!("candidate exited before startup health confirmation with {status}"),
                )
                .await;
            }
            Ok(None) => {}
            Err(wait_error) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return rollback_and_restart_candidate(
                    &current_exe,
                    &backup_path,
                    &tx,
                    job_id,
                    version,
                    format!("failed to monitor candidate process: {wait_error}"),
                )
                .await;
            }
        }

        if started.elapsed() >= crate::upgrade::startup_health_timeout() {
            let kill_error = child.kill().await.err();
            let _ = child.wait().await;
            let reason = kill_error.map_or_else(
                || "candidate missed the 90s startup health window".to_string(),
                |error| {
                    format!(
                        "candidate missed the 90s startup health window and could not be killed: {error}"
                    )
                },
            );
            return rollback_and_restart_candidate(
                &current_exe,
                &backup_path,
                &tx,
                job_id,
                version,
                reason,
            )
            .await;
        }

        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn rollback_and_restart_candidate(
    current_exe: &std::path::Path,
    backup_path: &std::path::Path,
    tx: &mpsc::Sender<AgentMessage>,
    job_id: Option<String>,
    version: &str,
    reason: String,
) -> anyhow::Result<()> {
    let recovery_error = format!("{reason}; previous Agent binary restored");
    match crate::upgrade::rollback_failed_candidate(
        current_exe,
        version,
        job_id.clone(),
        recovery_error.clone(),
    ) {
        Ok(()) => {
            tracing::warn!("{recovery_error}");
            crate::upgrade::restart_restored_binary(current_exe)?;
            Ok(())
        }
        Err(rollback_error) => {
            let error = format!("{reason}; rollback also failed: {rollback_error}");
            emit_upgrade_failure(
                tx,
                job_id,
                version.to_string(),
                UpgradeStage::Restarting,
                error.clone(),
                Some(backup_path.display().to_string()),
            )
            .await;
            anyhow::bail!(error);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        CapabilitiesConfig, CollectorConfig, FileConfig, IpChangeConfig, LogConfig, SecurityConfig,
        TailscaleConfig, UpgradeConfig,
    };
    use serverbee_common::constants::CapabilityDeniedReason;
    use tokio_tungstenite::tungstenite::http::Response;

    #[test]
    fn test_should_refresh_registration_on_unauthorized_handshake() {
        let config = AgentConfig {
            server_url: "http://127.0.0.1:9527".to_string(),
            token: "stale-token".to_string(),
            enrollment_code: "dev-key".to_string(),
            collector: CollectorConfig::default(),
            log: LogConfig::default(),
            file: FileConfig::default(),
            ip_change: IpChangeConfig::default(),
            upgrade: UpgradeConfig::default(),
            security: SecurityConfig::default(),
            capabilities: CapabilitiesConfig::default(),
            tailscale: TailscaleConfig::default(),
        };
        let err = anyhow::Error::new(tokio_tungstenite::tungstenite::Error::Http(
            Response::builder().status(401).body(None).unwrap(),
        ));

        assert!(should_refresh_registration(&config, &err));
    }

    #[test]
    fn test_should_not_refresh_registration_for_non_unauthorized_handshake() {
        let config = AgentConfig {
            server_url: "http://127.0.0.1:9527".to_string(),
            token: "stale-token".to_string(),
            enrollment_code: "dev-key".to_string(),
            collector: CollectorConfig::default(),
            log: LogConfig::default(),
            file: FileConfig::default(),
            ip_change: IpChangeConfig::default(),
            upgrade: UpgradeConfig::default(),
            security: SecurityConfig::default(),
            capabilities: CapabilitiesConfig::default(),
            tailscale: TailscaleConfig::default(),
        };
        let err = anyhow::Error::new(tokio_tungstenite::tungstenite::Error::Http(
            Response::builder().status(500).body(None).unwrap(),
        ));

        assert!(!should_refresh_registration(&config, &err));
    }

    #[test]
    fn test_build_ws_request_keeps_token_out_of_uri() {
        let config = AgentConfig {
            server_url: "https://example.com".to_string(),
            token: "agent-token-123".to_string(),
            enrollment_code: String::new(),
            collector: CollectorConfig::default(),
            log: LogConfig::default(),
            file: FileConfig::default(),
            ip_change: IpChangeConfig::default(),
            upgrade: UpgradeConfig::default(),
            security: SecurityConfig::default(),
            capabilities: CapabilitiesConfig::default(),
            tailscale: TailscaleConfig::default(),
        };

        let request = build_ws_request(&config).expect("request should build");

        assert_eq!(request.uri().to_string(), "wss://example.com/api/agent/ws");
        assert_eq!(
            request
                .headers()
                .get("authorization")
                .and_then(|value| value.to_str().ok()),
            Some("Bearer agent-token-123")
        );
    }

    #[test]
    fn test_is_private_ipv4_str_classifies_docker_bridge_and_rfc1918() {
        assert!(is_private_ipv4_str("172.17.0.1"));
        assert!(is_private_ipv4_str("172.18.0.1"));
        assert!(is_private_ipv4_str("10.0.0.5"));
        assert!(is_private_ipv4_str("192.168.1.1"));
        assert!(is_private_ipv4_str("169.254.1.1"));
        assert!(is_private_ipv4_str("127.0.0.1"));
        // RFC 6598 CGNAT (Tailscale 100.64.0.0/10) is non-public
        assert!(is_private_ipv4_str("100.64.0.0"));
        assert!(is_private_ipv4_str("100.100.100.100"));
        assert!(is_private_ipv4_str("100.127.255.255"));
        // Public addresses just outside 100.64.0.0/10 remain public
        assert!(!is_private_ipv4_str("100.63.255.255"));
        assert!(!is_private_ipv4_str("100.128.0.0"));
        assert!(!is_private_ipv4_str("8.8.8.8"));
        assert!(!is_private_ipv4_str("203.0.113.1"));
    }

    #[test]
    fn test_derive_interface_ips_tailscale_cgnat_never_pollutes_public_and_prefers_rfc1918() {
        // 1. Public IP wins even when tailscale0 appears first.
        let with_public = vec![
            NetworkInterface {
                name: "tailscale0".to_string(),
                ipv4: vec!["100.64.0.10".to_string()],
                ipv6: vec!["fd7a:115c:a1e0::10".to_string()],
            },
            NetworkInterface {
                name: "wan0".to_string(),
                ipv4: vec!["203.0.113.42".to_string()],
                ipv6: vec!["2001:db8::42".to_string()],
            },
        ];
        let (v4, v6) = derive_interface_ips(&with_public);
        assert_eq!(v4.as_deref(), Some("203.0.113.42"));
        assert_eq!(v6.as_deref(), Some("2001:db8::42"));

        // 2. RFC1918 LAN wins over CGNAT even when tailscale0 sorts before wlan0.
        let lan_and_cgnat = vec![
            NetworkInterface {
                name: "tailscale0".to_string(),
                ipv4: vec!["100.101.2.3".to_string()],
                ipv6: vec!["fd7a:115c:a1e0::2".to_string()],
            },
            NetworkInterface {
                name: "wlan0".to_string(),
                ipv4: vec!["192.168.1.50".to_string()],
                ipv6: vec!["fe80::50".to_string()],
            },
        ];
        let (v4, v6) = derive_interface_ips(&lan_and_cgnat);
        assert_eq!(v4.as_deref(), Some("192.168.1.50"));
        assert_eq!(v6.as_deref(), Some("fe80::50"));

        // 3. CGNAT is selected as fallback when no public or RFC1918 IP exists
        // (even alongside loopback).
        let cgnat_only = vec![
            NetworkInterface {
                name: "lo".to_string(),
                ipv4: vec!["127.0.0.1".to_string()],
                ipv6: vec![],
            },
            NetworkInterface {
                name: "tailscale0".to_string(),
                ipv4: vec!["100.101.2.3".to_string()],
                ipv6: vec!["fd7a:115c:a1e0::2".to_string()],
            },
        ];
        let (v4, v6) = derive_interface_ips(&cgnat_only);
        assert_eq!(v4.as_deref(), Some("100.101.2.3"));
        assert_eq!(v6.as_deref(), Some("fd7a:115c:a1e0::2"));
    }

    #[test]
    fn test_is_private_ipv6_str_classifies_ula_link_local_and_loopback() {
        assert!(is_private_ipv6_str("::1"));
        assert!(is_private_ipv6_str("fe80::1"));
        assert!(is_private_ipv6_str("fc00::1"));
        assert!(is_private_ipv6_str("fd12:3456:789a::1"));
        assert!(!is_private_ipv6_str("2001:db8::1"));
        assert!(!is_private_ipv6_str("2606:4700:4700::1111"));
    }

    #[test]
    fn test_derive_interface_ips_falls_back_to_private_when_no_public_available() {
        // If only private/docker addresses exist, still report one so the UI has
        // something to display. The server-side GeoIP path will detect and skip
        // it for country resolution.
        let interfaces = vec![NetworkInterface {
            name: "docker0".to_string(),
            ipv4: vec!["172.17.0.1".to_string()],
            ipv6: vec!["fe80::1".to_string()],
        }];
        let (v4, v6) = derive_interface_ips(&interfaces);
        assert_eq!(v4.as_deref(), Some("172.17.0.1"));
        assert_eq!(v6.as_deref(), Some("fe80::1"));
    }

    #[test]
    fn test_apply_external_ip_overrides_matching_stack() {
        // External IPv4 should replace ipv4 only.
        let (v4, v6) = apply_external_ip(
            Some("172.17.0.1".to_string()),
            Some("2001:db8::1".to_string()),
            Some("203.0.113.42".to_string()),
        );
        assert_eq!(v4.as_deref(), Some("203.0.113.42"));
        assert_eq!(v6.as_deref(), Some("2001:db8::1"));

        // External IPv6 should replace ipv6 only.
        let (v4, v6) = apply_external_ip(
            Some("10.0.0.1".to_string()),
            None,
            Some("2606:4700::1".to_string()),
        );
        assert_eq!(v4.as_deref(), Some("10.0.0.1"));
        assert_eq!(v6.as_deref(), Some("2606:4700::1"));

        // No external IP → pass-through.
        let (v4, v6) = apply_external_ip(
            Some("10.0.0.1".to_string()),
            Some("fe80::1".to_string()),
            None,
        );
        assert_eq!(v4.as_deref(), Some("10.0.0.1"));
        assert_eq!(v6.as_deref(), Some("fe80::1"));
    }

    #[tokio::test]
    async fn test_fetch_external_ip_returns_err_on_empty_url_list() {
        let urls: Vec<String> = vec![];
        let result = fetch_external_ip(&urls).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_spawn_external_ip_refresh_emits_ip_changed_on_delta() {
        // External discovery fails fast (closed local port), so the merged
        // result comes purely from the interface scan. It differs from the
        // stale baseline, so an IpChanged must reach cmd_result_tx carrying
        // the derived primaries plus the untouched interface list.
        let interfaces = vec![
            NetworkInterface {
                name: "docker0".to_string(),
                ipv4: vec!["172.17.0.1".to_string()],
                ipv6: vec![],
            },
            NetworkInterface {
                name: "eth0".to_string(),
                ipv4: vec!["203.0.113.42".to_string()],
                ipv6: vec!["2001:db8::1".to_string()],
            },
        ];
        let (tx, mut rx) = mpsc::channel(4);
        let firewall_manager = Arc::new(FirewallManager::new(Arc::new(CliNftExecutor)));

        spawn_external_ip_refresh(
            vec!["http://127.0.0.1:1/".to_string()],
            interfaces.clone(),
            Some("198.51.100.7".to_string()),
            None,
            tx,
            firewall_manager,
        );

        let msg = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("IpChanged should be emitted well before the timeout")
            .expect("cmd_result channel should stay open");
        match msg {
            AgentMessage::IpChanged {
                ipv4,
                ipv6,
                interfaces: reported,
            } => {
                assert_eq!(ipv4.as_deref(), Some("203.0.113.42"));
                assert_eq!(ipv6.as_deref(), Some("2001:db8::1"));
                assert_eq!(reported.len(), 2);
                assert_eq!(reported[0].name, "docker0");
                assert_eq!(reported[1].name, "eth0");
            }
            other => panic!("expected IpChanged, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_spawn_external_ip_refresh_stays_silent_when_unchanged() {
        // Same inputs, but the baseline already matches what the interfaces
        // derive: the refresh must return early without emitting anything.
        let interfaces = vec![NetworkInterface {
            name: "eth0".to_string(),
            ipv4: vec!["203.0.113.42".to_string()],
            ipv6: vec!["2001:db8::1".to_string()],
        }];
        let (tx, mut rx) = mpsc::channel(4);
        let firewall_manager = Arc::new(FirewallManager::new(Arc::new(CliNftExecutor)));

        spawn_external_ip_refresh(
            Vec::new(),
            interfaces,
            Some("203.0.113.42".to_string()),
            Some("2001:db8::1".to_string()),
            tx,
            firewall_manager,
        );

        // The task returns early and drops its sender, so the receiver closes
        // instead of yielding a message.
        let received = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("the refresh task should finish and drop its sender");
        assert!(
            received.is_none(),
            "an unchanged refresh must not emit IpChanged, got {received:?}"
        );
    }

    // ----------------------------------------------------------------------
    // Pure-helper coverage (no I/O, no managers).
    // ----------------------------------------------------------------------

    #[test]
    fn test_build_ws_url_rewrites_schemes_and_trims_trailing_slash() {
        let mk = |url: &str| {
            let c = AgentConfig {
                server_url: url.to_string(),
                token: "t".to_string(),
                enrollment_code: String::new(),
                collector: CollectorConfig::default(),
                log: LogConfig::default(),
                file: FileConfig::default(),
                ip_change: IpChangeConfig::default(),
                upgrade: UpgradeConfig::default(),
                security: SecurityConfig::default(),
                capabilities: CapabilitiesConfig::default(),
                tailscale: TailscaleConfig::default(),
            };
            build_ws_url(&c).unwrap()
        };
        assert_eq!(mk("https://example.com"), "wss://example.com/api/agent/ws");
        assert_eq!(mk("http://example.com"), "ws://example.com/api/agent/ws");
        // trailing slash trimmed before appending the path
        assert_eq!(mk("https://example.com/"), "wss://example.com/api/agent/ws");
        // schemeless host gets ws:// prefix
        assert_eq!(mk("example.com:9527"), "ws://example.com:9527/api/agent/ws");
    }

    #[test]
    fn test_collect_interface_ips_is_sorted_and_well_formed() {
        // Real host scan: we can't assert specific addresses, but the result
        // must be name-sorted and every reported interface must carry at least
        // one address.
        let ifaces = collect_interface_ips();
        for w in ifaces.windows(2) {
            assert!(w[0].name <= w[1].name, "interfaces not name-sorted");
        }
        for iface in &ifaces {
            assert!(
                !iface.ipv4.is_empty() || !iface.ipv6.is_empty(),
                "empty interface should not be reported: {}",
                iface.name
            );
        }
    }

    // ----------------------------------------------------------------------
    // Upgrade progress/failure emitters — pure channel-send helpers.
    // ----------------------------------------------------------------------

    #[tokio::test]
    async fn test_emit_upgrade_helpers_swallow_closed_channel() {
        // Dropping the receiver makes send() fail; the helper must log-and-return
        // rather than panic (the send error is intentionally ignored).
        let (tx, rx) = mpsc::channel::<AgentMessage>(1);
        drop(rx);
        // Neither call should panic on the closed channel.
        emit_upgrade_progress(&tx, None, "1.0.0", UpgradeStage::Downloading).await;
        emit_upgrade_failure(
            &tx,
            None,
            "1.0.0".to_string(),
            UpgradeStage::Downloading,
            "x".to_string(),
            None,
        )
        .await;
    }

    // ----------------------------------------------------------------------
    // End-to-end connect/handshake/send/receive/reconnect coverage against a
    // FAKE in-process WebSocket server.
    //
    // These tests drive the *real* connection entry points
    // (`connect_and_report` and `run_with_external`) over a loopback TCP
    // socket so the handshake parse, SystemInfo/Report send loop, the
    // receive/dispatch loop for several ServerMessage variants, server-
    // initiated Close, and the reconnect-with-backoff path all execute
    // against an actual WebSocket — not a mock sink.
    //
    // Everything is bounded by `tokio::time::timeout` so a stuck path fails
    // fast instead of hanging the suite. Network-touching background work
    // (external IP discovery, IP-change polling) is disabled via the config
    // so the only frames the fake server observes come from the code under
    // test.
    // ----------------------------------------------------------------------

    use tokio::net::TcpListener;
    use tokio_tungstenite::WebSocketStream;
    use tokio_tungstenite::tungstenite::Message as WsMessage;

    /// Server-side half of an accepted fake connection.
    type ServerWs = WebSocketStream<tokio::net::TcpStream>;

    /// All capability bits set — every success arm runs.
    const ALL_CAPS: u32 = serverbee_common::constants::CAP_VALID_MASK;

    fn enabled_file_cfg(root: &std::path::Path) -> FileConfig {
        FileConfig {
            enabled: true,
            root_paths: vec![root.to_string_lossy().to_string()],
            ..FileConfig::default()
        }
    }

    /// Build a reporter config that points at the given loopback `ws_addr`
    /// (`host:port`) and disables every network-touching background task so
    /// the fake server only ever sees frames produced by the connect/report
    /// loop itself. `state_dir` is a throwaway temp dir so the capability
    /// grant store/supervisor never touch a real `/var/lib` path.
    fn e2e_config(ws_addr: &std::net::SocketAddr, state_dir: &std::path::Path) -> AgentConfig {
        AgentConfig {
            // build_ws_url prepends ws:// for a schemeless host:port.
            server_url: ws_addr.to_string(),
            token: "e2e-token".to_string(),
            enrollment_code: String::new(),
            collector: CollectorConfig::default(),
            log: LogConfig::default(),
            file: FileConfig::default(),
            ip_change: IpChangeConfig {
                // Disable the interface-delta poller AND clear the external IP
                // URL list so no public-IP HTTP probe is ever spawned.
                enabled: false,
                external_ip_urls: vec![],
                interval_secs: 3600,
            },
            upgrade: UpgradeConfig::default(),
            security: SecurityConfig::default(),
            capabilities: CapabilitiesConfig {
                state_dir: state_dir.to_string_lossy().to_string(),
                ..CapabilitiesConfig::default()
            },
            tailscale: TailscaleConfig {
                socket_path: state_dir
                    .join("no-tailscale.sock")
                    .to_string_lossy()
                    .to_string(),
                discover: false,
                disable_cli_fallback_for_test: true,
            },
        }
    }

    /// Bind a loopback listener and return it plus its bound address.
    async fn bind_fake_server() -> (TcpListener, std::net::SocketAddr) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local_addr");
        (listener, addr)
    }

    /// Accept one TCP connection and complete the WebSocket handshake.
    async fn accept_ws(listener: &TcpListener) -> ServerWs {
        let (stream, _) = listener.accept().await.expect("accept");
        tokio_tungstenite::accept_async(stream)
            .await
            .expect("ws handshake")
    }

    /// Send a `Welcome` frame from the server side, advertising the given
    /// report interval (seconds).
    async fn send_welcome(ws: &mut ServerWs, report_interval: u32) {
        let welcome = ServerMessage::Welcome {
            capability_event_ack: false,
            server_id: "fake-server".to_string(),
            protocol_version: serverbee_common::constants::PROTOCOL_VERSION,
            report_interval,
            capabilities: None,
        };
        let json = serde_json::to_string(&welcome).unwrap();
        ws.send(WsMessage::Text(json.into()))
            .await
            .expect("send welcome");
    }

    /// Send any `ServerMessage` as a text frame.
    async fn send_server_msg(ws: &mut ServerWs, msg: &ServerMessage) {
        let json = serde_json::to_string(msg).unwrap();
        ws.send(WsMessage::Text(json.into()))
            .await
            .expect("send server msg");
    }

    /// Send a raw text frame verbatim. Used for hand-rolled JSON (entries whose
    /// constructor shape we don't want to depend on) and for deliberately
    /// malformed / unknown-variant payloads.
    async fn send_raw_text(ws: &mut ServerWs, text: &str) {
        ws.send(WsMessage::Text(text.to_string().into()))
            .await
            .expect("send raw text");
    }

    /// Read text frames from the agent until one decodes into an
    /// `AgentMessage` matching `pred`, returning it. Pings/Pongs/binary frames
    /// and non-matching messages are skipped. Bounded by the outer timeout the
    /// caller wraps this in.
    async fn read_agent_until<F>(ws: &mut ServerWs, mut pred: F) -> AgentMessage
    where
        F: FnMut(&AgentMessage) -> bool,
    {
        loop {
            let frame = ws
                .next()
                .await
                .expect("stream ended before match")
                .expect("ws read error");
            if let WsMessage::Text(text) = frame
                && let Ok(msg) = serde_json::from_str::<AgentMessage>(text.as_str())
                && pred(&msg)
            {
                return msg;
            }
        }
    }

    /// Helper: perform the standard server-side handshake — receive the
    /// agent's first `SystemInfo`, then send an `Ack` for it. Returns the
    /// SystemInfo frame for assertions.
    async fn handshake_collect_system_info(ws: &mut ServerWs) -> AgentMessage {
        let info = read_agent_until(ws, |m| matches!(m, AgentMessage::SystemInfo { .. })).await;
        if let AgentMessage::SystemInfo { msg_id, .. } = &info {
            send_server_msg(
                ws,
                &ServerMessage::Ack {
                    msg_id: msg_id.clone(),
                },
            )
            .await;
        }
        info
    }

    /// Drive `connect_and_report` to completion (or error) with no external
    /// stream, bounded by `dur`. Returns the loop's result; `Elapsed` on the
    /// outer timeout means the connection was still live (never closed).
    async fn run_connect_once(
        reporter: &mut Reporter,
        dur: Duration,
    ) -> Result<anyhow::Result<()>, tokio::time::error::Elapsed> {
        let mut external: Option<mpsc::Receiver<AgentMessage>> = None;
        tokio::time::timeout(dur, reporter.connect_and_report(&mut external)).await
    }

    #[tokio::test]
    async fn test_e2e_handshake_sends_system_info_after_welcome() {
        // Handshake + Welcome parse + first send: after the server sends
        // Welcome, the agent must emit a SystemInfo frame carrying its
        // effective capabilities. Then the server closes and the connect loop
        // returns Ok.
        let (listener, addr) = bind_fake_server().await;
        let tmp = tempfile::tempdir().unwrap();
        let mut reporter = Reporter::new(
            e2e_config(&addr, tmp.path()),
            CapabilityAuthority::fixed(ALL_CAPS),
        );

        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 1).await;
            let info = handshake_collect_system_info(&mut ws).await;
            // Tell the agent to shut the connection down cleanly.
            ws.send(WsMessage::Close(None)).await.ok();
            info
        });

        let connect = run_connect_once(&mut reporter, Duration::from_secs(10)).await;

        let info = tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("server task timed out")
            .expect("server task panicked");

        // The very first agent frame after Welcome is SystemInfo with our caps.
        match info {
            AgentMessage::SystemInfo {
                agent_local_capabilities,
                ..
            } => {
                assert_eq!(
                    agent_local_capabilities,
                    Some(ALL_CAPS),
                    "SystemInfo must report the agent's effective capabilities"
                );
            }
            other => panic!("expected SystemInfo, got {other:?}"),
        }

        // Server-initiated Close makes connect_and_report return Ok(()).
        let connect = connect.expect("connect loop should finish before the timeout");
        assert!(
            connect.is_ok(),
            "clean server Close should yield Ok: {connect:?}"
        );
    }

    #[tokio::test]
    async fn test_e2e_unexpected_first_message_uses_default_interval() {
        let (listener, addr) = bind_fake_server().await;
        let tmp = tempfile::tempdir().unwrap();
        let mut reporter = Reporter::new(
            e2e_config(&addr, tmp.path()),
            CapabilityAuthority::fixed(ALL_CAPS),
        );

        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_server_msg(&mut ws, &ServerMessage::Ping).await;
            let info = handshake_collect_system_info(&mut ws).await;
            ws.send(WsMessage::Close(None)).await.ok();
            info
        });

        let connect = run_connect_once(&mut reporter, Duration::from_secs(10)).await;
        let info = tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("server task timed out")
            .expect("server task panicked");

        assert!(matches!(info, AgentMessage::SystemInfo { .. }));
        assert!(
            connect
                .expect("connect loop should finish before the timeout")
                .is_ok(),
            "an unexpected first application message should fall back and keep reporting"
        );
    }

    #[tokio::test]
    async fn test_e2e_binary_first_message_uses_default_interval() {
        let (listener, addr) = bind_fake_server().await;
        let tmp = tempfile::tempdir().unwrap();
        let mut reporter = Reporter::new(
            e2e_config(&addr, tmp.path()),
            CapabilityAuthority::fixed(ALL_CAPS),
        );

        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            ws.send(WsMessage::Binary(vec![1, 2, 3].into()))
                .await
                .expect("send binary preface");
            let info = handshake_collect_system_info(&mut ws).await;
            ws.send(WsMessage::Close(None)).await.ok();
            info
        });

        let connect = run_connect_once(&mut reporter, Duration::from_secs(10)).await;
        let info = tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("server task timed out")
            .expect("server task panicked");

        assert!(matches!(info, AgentMessage::SystemInfo { .. }));
        assert!(
            connect
                .expect("connect loop should finish before the timeout")
                .is_ok(),
            "a non-text first frame should fall back and keep reporting"
        );
    }

    #[tokio::test]
    async fn test_e2e_malformed_welcome_is_rejected() {
        let (listener, addr) = bind_fake_server().await;
        let tmp = tempfile::tempdir().unwrap();
        let mut reporter = Reporter::new(
            e2e_config(&addr, tmp.path()),
            CapabilityAuthority::fixed(ALL_CAPS),
        );

        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_raw_text(&mut ws, "{not-json").await;
        });

        let connect = run_connect_once(&mut reporter, Duration::from_secs(10))
            .await
            .expect("malformed welcome should fail before the timeout");
        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("server task timed out")
            .expect("server task panicked");

        assert!(connect.is_err(), "malformed Welcome JSON must be rejected");
    }

    #[tokio::test]
    async fn test_e2e_external_message_is_forwarded() {
        let (listener, addr) = bind_fake_server().await;
        let tmp = tempfile::tempdir().unwrap();
        let mut reporter = Reporter::new(
            e2e_config(&addr, tmp.path()),
            CapabilityAuthority::fixed(ALL_CAPS),
        );
        let (external_tx, external_rx) = mpsc::channel(1);
        external_tx
            .send(AgentMessage::IpChanged {
                ipv4: Some("203.0.113.9".to_string()),
                ipv6: None,
                interfaces: Vec::new(),
            })
            .await
            .expect("queue external message");
        let mut external = Some(external_rx);

        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 30).await;
            let _ = handshake_collect_system_info(&mut ws).await;
            let forwarded = read_agent_until(&mut ws, |msg| {
                matches!(
                    msg,
                    AgentMessage::IpChanged {
                        ipv4: Some(ipv4),
                        ..
                    } if ipv4 == "203.0.113.9"
                )
            })
            .await;
            ws.send(WsMessage::Close(None)).await.ok();
            forwarded
        });

        let connect = tokio::time::timeout(
            Duration::from_secs(10),
            reporter.connect_and_report(&mut external),
        )
        .await
        .expect("connect loop should finish before the timeout");
        let forwarded = tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("server task timed out")
            .expect("server task panicked");

        assert!(matches!(forwarded, AgentMessage::IpChanged { .. }));
        assert!(connect.is_ok(), "clean close should still return Ok");
    }

    #[tokio::test]
    async fn test_e2e_report_loop_emits_periodic_reports() {
        // Send loop: with a 1s report interval the agent must push at least one
        // Report frame on its own (driven by the collector + interval), which
        // the fake server reads off the wire.
        let (listener, addr) = bind_fake_server().await;
        let tmp = tempfile::tempdir().unwrap();
        let mut reporter = Reporter::new(
            e2e_config(&addr, tmp.path()),
            CapabilityAuthority::fixed(ALL_CAPS),
        );

        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 1).await;
            let _ = handshake_collect_system_info(&mut ws).await;
            // Wait for an unsolicited Report (interval-driven, ~1s).
            let report = tokio::time::timeout(
                Duration::from_secs(8),
                read_agent_until(&mut ws, |m| matches!(m, AgentMessage::Report(_))),
            )
            .await
            .expect("no Report observed within bound");
            ws.send(WsMessage::Close(None)).await.ok();
            report
        });

        let _ = run_connect_once(&mut reporter, Duration::from_secs(12)).await;

        let report = tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("server task timed out")
            .expect("server task panicked");
        assert!(
            matches!(report, AgentMessage::Report(_)),
            "expected a periodic Report frame"
        );
    }

    #[tokio::test]
    async fn test_e2e_receive_dispatch_ping_pong() {
        // Receive/dispatch loop: a server-sent Ping must round-trip into an
        // agent Pong over the real socket.
        let (listener, addr) = bind_fake_server().await;
        let tmp = tempfile::tempdir().unwrap();
        let mut reporter = Reporter::new(
            e2e_config(&addr, tmp.path()),
            CapabilityAuthority::fixed(ALL_CAPS),
        );

        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 30).await;
            let _ = handshake_collect_system_info(&mut ws).await;
            send_server_msg(&mut ws, &ServerMessage::Ping).await;
            let pong = read_agent_until(&mut ws, |m| matches!(m, AgentMessage::Pong)).await;
            ws.send(WsMessage::Close(None)).await.ok();
            pong
        });

        let _ = run_connect_once(&mut reporter, Duration::from_secs(10)).await;

        let pong = tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("server task timed out")
            .expect("server task panicked");
        assert!(matches!(pong, AgentMessage::Pong), "Ping must yield Pong");
    }

    #[tokio::test]
    async fn test_e2e_receive_dispatch_exec_returns_task_result() {
        // Receive/dispatch + spawned execution + background-result forwarding:
        // a server Exec drives execute_command and the resulting TaskResult is
        // forwarded back over the WS via the cmd_result channel arm of the
        // select! loop.
        let (listener, addr) = bind_fake_server().await;
        let tmp = tempfile::tempdir().unwrap();
        let mut reporter = Reporter::new(
            e2e_config(&addr, tmp.path()),
            CapabilityAuthority::fixed(ALL_CAPS),
        );

        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 30).await;
            let _ = handshake_collect_system_info(&mut ws).await;
            send_server_msg(
                &mut ws,
                &ServerMessage::Exec {
                    task_id: "e2e-task".to_string(),
                    command: "printf e2e-out".to_string(),
                    timeout: Some(5),
                },
            )
            .await;
            let result = tokio::time::timeout(
                Duration::from_secs(10),
                read_agent_until(&mut ws, |m| matches!(m, AgentMessage::TaskResult { .. })),
            )
            .await
            .expect("no TaskResult within bound");
            ws.send(WsMessage::Close(None)).await.ok();
            result
        });

        let _ = run_connect_once(&mut reporter, Duration::from_secs(15)).await;

        let result = tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("server task timed out")
            .expect("server task panicked");
        match result {
            AgentMessage::TaskResult { result, .. } => {
                assert_eq!(result.task_id, "e2e-task");
                assert_eq!(result.exit_code, 0);
                assert!(result.output.contains("e2e-out"));
            }
            other => panic!("expected TaskResult, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_e2e_ping_tasks_sync_then_close_is_clean() {
        // A non-reply ServerMessage (PingTasksSync with an empty list) is
        // dispatched without producing a WS frame, and the subsequent
        // server-initiated Close still returns Ok — exercising the
        // receive-dispatch path for a "silent" variant plus the Close arm.
        let (listener, addr) = bind_fake_server().await;
        let tmp = tempfile::tempdir().unwrap();
        let mut reporter = Reporter::new(
            e2e_config(&addr, tmp.path()),
            CapabilityAuthority::fixed(ALL_CAPS),
        );

        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 30).await;
            let _ = handshake_collect_system_info(&mut ws).await;
            send_server_msg(&mut ws, &ServerMessage::PingTasksSync { tasks: vec![] }).await;
            // Then a server Ping to confirm the loop is still alive and
            // processing after the silent sync.
            send_server_msg(&mut ws, &ServerMessage::Ping).await;
            let _ = read_agent_until(&mut ws, |m| matches!(m, AgentMessage::Pong)).await;
            ws.send(WsMessage::Close(None)).await.ok();
        });

        let connect = run_connect_once(&mut reporter, Duration::from_secs(10)).await;

        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("server task timed out")
            .expect("server task panicked");
        let connect = connect.expect("connect loop should finish before the timeout");
        assert!(
            connect.is_ok(),
            "clean close after sync should be Ok: {connect:?}"
        );
    }

    #[tokio::test]
    async fn test_e2e_connect_failure_to_closed_port_is_error() {
        // Connect-failure path: pointing at a bound-then-closed port makes the
        // TCP/WS connect fail, so connect_and_report returns Err (which the
        // run_with_external loop turns into a backoff+retry).
        let (listener, addr) = bind_fake_server().await;
        // Drop the listener so the port refuses connections.
        drop(listener);
        let tmp = tempfile::tempdir().unwrap();
        let mut reporter = Reporter::new(
            e2e_config(&addr, tmp.path()),
            CapabilityAuthority::fixed(ALL_CAPS),
        );

        let connect = run_connect_once(&mut reporter, Duration::from_secs(10)).await;
        let connect = connect.expect("connect should fail fast, not hang");
        assert!(
            connect.is_err(),
            "connecting to a closed port must surface an error"
        );
    }

    #[tokio::test]
    async fn test_e2e_run_loop_reconnects_after_server_close() {
        // Reconnect-with-backoff: run_with_external loops forever. The fake
        // server accepts connection #1, completes the handshake, then closes.
        // After a (jittered, ~0.5-1.2s) backoff the agent must dial again and
        // we observe a *second* accepted+handshaked connection. The whole loop
        // is bounded by an outer timeout that aborts the never-returning task.
        let (listener, addr) = bind_fake_server().await;
        let tmp = tempfile::tempdir().unwrap();
        let mut reporter = Reporter::new(
            e2e_config(&addr, tmp.path()),
            CapabilityAuthority::fixed(ALL_CAPS),
        );

        // Server: accept two connections; each time send Welcome, read
        // SystemInfo, then close. Signal each successful handshake.
        let (hs_tx, mut hs_rx) = mpsc::channel::<u32>(2);
        let server = tokio::spawn(async move {
            for n in 1..=2u32 {
                let mut ws = accept_ws(&listener).await;
                send_welcome(&mut ws, 30).await;
                let _ = read_agent_until(&mut ws, |m| matches!(m, AgentMessage::SystemInfo { .. }))
                    .await;
                hs_tx.send(n).await.ok();
                ws.send(WsMessage::Close(None)).await.ok();
                // Give the agent a moment to observe the close before we loop
                // back to accept the reconnect.
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });

        // Drive the real reconnect loop in the background; abort it once we've
        // confirmed the reconnect so the forever-loop can't outlive the test.
        let agent = tokio::spawn(async move {
            // run_with_external takes the external stream by value; None for tests.
            reporter.run_with_external(None).await;
        });

        // First handshake.
        let first = tokio::time::timeout(Duration::from_secs(8), hs_rx.recv())
            .await
            .expect("first handshake timed out")
            .expect("server dropped before first handshake");
        assert_eq!(first, 1);

        // Second handshake — only reachable if the agent reconnected after the
        // server's first Close (i.e. the run_with_external backoff/retry path).
        let second = tokio::time::timeout(Duration::from_secs(8), hs_rx.recv())
            .await
            .expect("agent did not reconnect within bound")
            .expect("server dropped before reconnect");
        assert_eq!(second, 2, "agent must reconnect after a clean server close");

        agent.abort();
        let _ = tokio::time::timeout(Duration::from_secs(5), server).await;
    }

    // ----------------------------------------------------------------------
    // Additional inbound-dispatch coverage through the REAL select! loop.
    //
    // Each test below drives a single, previously-uncovered `ServerMessage`
    // dispatch arm end-to-end over the fake WS server. We follow the same
    // handshake recipe (accept -> Welcome -> read SystemInfo -> Ack), push one
    // control message, observe (or assert the absence of) the agent's reply on
    // the wire, then Close. Everything stays bounded by tokio::time::timeout so
    // a stuck arm fails fast. Docker-over-socket and wss/TLS arms are skipped:
    // they genuinely require a live daemon or a real certificate.
    // ----------------------------------------------------------------------

    /// Drive `run_connect_once` to completion in the background and join the
    /// server task, both bounded. Returns the server task's value.
    async fn drive_e2e<T>(
        reporter: &mut Reporter,
        server: tokio::task::JoinHandle<T>,
        connect_bound: Duration,
    ) -> T {
        let _ = run_connect_once(reporter, connect_bound).await;
        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("server task timed out")
            .expect("server task panicked")
    }

    #[tokio::test]
    async fn test_e2e_dispatch_network_probe_sync_is_silent() {
        // NetworkProbeSync with an empty target list is dispatched without
        // producing any WS frame. We confirm liveness afterwards with a
        // Ping->Pong round-trip so the silent arm can't simply have wedged
        // the loop.
        let (listener, addr) = bind_fake_server().await;
        let tmp = tempfile::tempdir().unwrap();
        let mut reporter = Reporter::new(
            e2e_config(&addr, tmp.path()),
            CapabilityAuthority::fixed(ALL_CAPS),
        );

        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 30).await;
            let _ = handshake_collect_system_info(&mut ws).await;
            send_server_msg(
                &mut ws,
                &ServerMessage::NetworkProbeSync {
                    targets: vec![],
                    interval: 30,
                    packet_count: 3,
                },
            )
            .await;
            // Liveness check: the loop is still processing inbound frames.
            send_server_msg(&mut ws, &ServerMessage::Ping).await;
            let pong = read_agent_until(&mut ws, |m| matches!(m, AgentMessage::Pong)).await;
            ws.send(WsMessage::Close(None)).await.ok();
            pong
        });

        let pong = drive_e2e(&mut reporter, server, Duration::from_secs(10)).await;
        assert!(matches!(pong, AgentMessage::Pong));
    }

    #[tokio::test]
    async fn test_e2e_dispatch_ip_quality_sync_and_run_now_are_silent() {
        // IpQualitySync + IpQualityRunNow are accepted silently when the
        // capability is present (default ALL_CAPS includes CAP_IP_QUALITY).
        // No WS frame results; we confirm liveness with Ping->Pong.
        let (listener, addr) = bind_fake_server().await;
        let tmp = tempfile::tempdir().unwrap();
        let mut reporter = Reporter::new(
            e2e_config(&addr, tmp.path()),
            CapabilityAuthority::fixed(ALL_CAPS),
        );

        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 30).await;
            let _ = handshake_collect_system_info(&mut ws).await;
            send_server_msg(
                &mut ws,
                &ServerMessage::IpQualitySync {
                    services: vec![],
                    interval_hours: 12,
                },
            )
            .await;
            send_server_msg(&mut ws, &ServerMessage::IpQualityRunNow).await;
            send_server_msg(&mut ws, &ServerMessage::Ping).await;
            let pong = read_agent_until(&mut ws, |m| matches!(m, AgentMessage::Pong)).await;
            ws.send(WsMessage::Close(None)).await.ok();
            pong
        });

        let pong = drive_e2e(&mut reporter, server, Duration::from_secs(10)).await;
        assert!(matches!(pong, AgentMessage::Pong));
    }

    #[tokio::test]
    async fn test_e2e_dispatch_terminal_open_denied_then_input_resize_close_noop() {
        // TerminalOpen with CAP_TERMINAL revoked: the manager routes to its
        // denied path (no PTY spawned) and emits a TerminalEvent::Error, which
        // the select! loop's term_rx arm forwards over the WS as a
        // TerminalError frame — exercising both the TerminalOpen dispatch arm
        // AND the terminal-event forwarding arm end-to-end. The subsequent
        // input/resize/close ops target a session that was never created, so
        // they are safe no-ops. We assert we see the TerminalError frame and
        // that the loop survives (Ping->Pong afterward).
        let (listener, addr) = bind_fake_server().await;
        let tmp = tempfile::tempdir().unwrap();
        let caps = ALL_CAPS & !serverbee_common::constants::CAP_TERMINAL;
        let mut reporter = Reporter::new(
            e2e_config(&addr, tmp.path()),
            CapabilityAuthority::fixed(caps),
        );

        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 30).await;
            let _ = handshake_collect_system_info(&mut ws).await;
            send_server_msg(
                &mut ws,
                &ServerMessage::TerminalOpen {
                    session_id: "term-1".to_string(),
                    rows: 24,
                    cols: 80,
                },
            )
            .await;
            // The denied open surfaces a TerminalError over the WS.
            let err = read_agent_until(&mut ws, |m| {
                matches!(m, AgentMessage::TerminalError { session_id, .. } if session_id == "term-1")
            })
            .await;
            // Input/resize/close on the never-opened session are no-ops.
            send_server_msg(
                &mut ws,
                &ServerMessage::TerminalInput {
                    session_id: "term-1".to_string(),
                    data: "aGk=".to_string(),
                },
            )
            .await;
            send_server_msg(
                &mut ws,
                &ServerMessage::TerminalResize {
                    session_id: "term-1".to_string(),
                    rows: 30,
                    cols: 100,
                },
            )
            .await;
            send_server_msg(
                &mut ws,
                &ServerMessage::TerminalClose {
                    session_id: "term-1".to_string(),
                },
            )
            .await;
            send_server_msg(&mut ws, &ServerMessage::Ping).await;
            let pong = read_agent_until(&mut ws, |m| matches!(m, AgentMessage::Pong)).await;
            ws.send(WsMessage::Close(None)).await.ok();
            (err, pong)
        });

        let (err, pong) = drive_e2e(&mut reporter, server, Duration::from_secs(10)).await;
        assert!(
            matches!(err, AgentMessage::TerminalError { session_id, .. } if session_id == "term-1"),
            "denied terminal open must surface a TerminalError over the WS"
        );
        assert!(matches!(pong, AgentMessage::Pong));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_e2e_terminal_grant_expiry_tears_down_live_session() {
        // A live PTY session opened under a temporary terminal grant must be
        // torn down when the grant expires: the reconcile step in the
        // transition arm closes the session (TerminalError over the WS) and
        // the CapabilitiesChanged announcement drops the terminal bit.
        use crate::capability_grants::store::GrantRecord;

        let (listener, addr) = bind_fake_server().await;
        let tmp = tempfile::tempdir().unwrap();
        let base = ALL_CAPS & !serverbee_common::constants::CAP_TERMINAL;

        // Seed a grant that expires shortly after the session is opened.
        let config = e2e_config(&addr, tmp.path());
        let grants_path = config.capabilities.grants_path();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let mut store = crate::capability_grants::store::CapabilityGrantStore::load(&grants_path);
        store.upsert(
            GrantRecord {
                cap: "terminal".into(),
                granted_at: now,
                // Generous window: the PTY must be observably started before
                // the grant expires, even on a loaded CI machine.
                expires_at: now + 5,
                granted_by: "root".into(),
                reason: Some("e2e".into()),
            },
            now,
        );
        store.flush().unwrap();

        let authority = CapabilityAuthority::new(base, grants_path);
        tokio::spawn(Arc::clone(&authority).run(Duration::from_millis(100)));
        let mut reporter = Reporter::new(config, authority);

        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 30).await;
            let info = handshake_collect_system_info(&mut ws).await;
            send_server_msg(
                &mut ws,
                &ServerMessage::TerminalOpen {
                    session_id: "term-live".to_string(),
                    rows: 24,
                    cols: 80,
                },
            )
            .await;
            // The grant is active, so the PTY actually starts.
            let _started = read_agent_until(&mut ws, |m| {
                matches!(m, AgentMessage::TerminalStarted { session_id } if session_id == "term-live")
            })
            .await;
            // On expiry the reconcile step closes the session...
            let err = read_agent_until(&mut ws, |m| {
                matches!(
                    m,
                    AgentMessage::TerminalError { session_id, error }
                        if session_id == "term-live" && error.contains("capability")
                )
            })
            .await;
            // ...and the transition is announced without the terminal bit.
            let changed = read_agent_until(&mut ws, |m| {
                matches!(m, AgentMessage::CapabilitiesChanged { .. })
            })
            .await;
            ws.send(WsMessage::Close(None)).await.ok();
            (info, err, changed)
        });

        let (info, _err, changed) = drive_e2e(&mut reporter, server, Duration::from_secs(15)).await;
        assert!(
            reporter.capabilities.pending_events().unwrap().is_empty(),
            "Legacy attempted transitions must not replay after a future peer upgrade"
        );

        // The initial SystemInfo carried the granted terminal capability.
        match info {
            AgentMessage::SystemInfo {
                agent_local_capabilities,
                ..
            } => assert_eq!(
                agent_local_capabilities,
                Some(ALL_CAPS),
                "grant must be folded into the caps reported at connect"
            ),
            other => panic!("expected SystemInfo, got {other:?}"),
        }
        match changed {
            AgentMessage::CapabilitiesChanged {
                capabilities,
                changes,
                ..
            } => {
                assert_eq!(capabilities, base, "expiry must drop the terminal bit");
                assert!(
                    changes.iter().any(|c| c.cap == "terminal"),
                    "the transition must carry the terminal change event"
                );
            }
            other => panic!("expected CapabilitiesChanged, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_e2e_dispatch_blocklist_reset_forwards_ack() {
        // BlocklistReset routes into the FirewallManager and forwards its
        // BlocklistResetAck reply straight back over the WS. On a host without
        // `nft` (macOS CI) the wipe fails but the manager still returns the
        // ack, so the dispatcher always emits exactly one reply frame.
        let (listener, addr) = bind_fake_server().await;
        let tmp = tempfile::tempdir().unwrap();
        let mut reporter = Reporter::new(
            e2e_config(&addr, tmp.path()),
            CapabilityAuthority::fixed(ALL_CAPS),
        );

        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 30).await;
            let _ = handshake_collect_system_info(&mut ws).await;
            send_server_msg(&mut ws, &ServerMessage::BlocklistReset).await;
            let ack = read_agent_until(&mut ws, |m| {
                matches!(m, AgentMessage::BlocklistResetAck { .. })
            })
            .await;
            ws.send(WsMessage::Close(None)).await.ok();
            ack
        });

        let ack = drive_e2e(&mut reporter, server, Duration::from_secs(10)).await;
        assert!(matches!(ack, AgentMessage::BlocklistResetAck { .. }));
    }

    #[tokio::test]
    async fn test_e2e_dispatch_blocklist_sync_forwards_ack() {
        // BlocklistSync (full-state) routes into the FirewallManager and
        // forwards its BlocklistAck reply over the WS. The apply fails without
        // `nft` but the manager still returns a (failed-state) ack frame.
        let (listener, addr) = bind_fake_server().await;
        let tmp = tempfile::tempdir().unwrap();
        let mut reporter = Reporter::new(
            e2e_config(&addr, tmp.path()),
            CapabilityAuthority::fixed(ALL_CAPS),
        );

        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 30).await;
            let _ = handshake_collect_system_info(&mut ws).await;
            // Build a single-entry full-state sync via JSON so we don't depend
            // on the exact BlockEntry constructor shape.
            send_raw_text(
                &mut ws,
                r#"{"type":"blocklist_sync","entries":[{"id":"b1","target":"1.2.3.4/32","family":4}]}"#,
            )
            .await;
            let ack =
                read_agent_until(&mut ws, |m| matches!(m, AgentMessage::BlocklistAck { .. })).await;
            ws.send(WsMessage::Close(None)).await.ok();
            ack
        });

        let ack = drive_e2e(&mut reporter, server, Duration::from_secs(10)).await;
        assert!(matches!(ack, AgentMessage::BlocklistAck { .. }));
    }

    #[tokio::test]
    async fn test_e2e_dispatch_file_list_denied_replies_over_ws() {
        // CAP_FILE revoked: FileList replies with a FileListResult carrying the
        // "disabled" error directly over the WS (the capability-absent branch).
        let (listener, addr) = bind_fake_server().await;
        let tmp = tempfile::tempdir().unwrap();
        let caps = ALL_CAPS & !serverbee_common::constants::CAP_FILE;
        let mut reporter = Reporter::new(
            e2e_config(&addr, tmp.path()),
            CapabilityAuthority::fixed(caps),
        );

        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 30).await;
            let _ = handshake_collect_system_info(&mut ws).await;
            send_server_msg(
                &mut ws,
                &ServerMessage::FileList {
                    msg_id: "fl-1".to_string(),
                    path: "/tmp".to_string(),
                },
            )
            .await;
            let reply = read_agent_until(&mut ws, |m| {
                matches!(m, AgentMessage::FileListResult { .. })
            })
            .await;
            ws.send(WsMessage::Close(None)).await.ok();
            reply
        });

        let reply = drive_e2e(&mut reporter, server, Duration::from_secs(10)).await;
        match reply {
            AgentMessage::FileListResult { msg_id, error, .. } => {
                assert_eq!(msg_id, "fl-1");
                assert!(
                    error.is_some_and(|e| e.contains("disabled")),
                    "disabled file capability must surface an error"
                );
            }
            other => panic!("expected FileListResult, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_e2e_dispatch_file_write_then_read_round_trips_content() {
        let (listener, addr) = bind_fake_server().await;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("round-trip.txt");
        std::fs::write(&path, b"before").unwrap();

        let state = tempfile::tempdir().unwrap();
        let mut config = e2e_config(&addr, state.path());
        config.file = enabled_file_cfg(root.path());
        let mut reporter = Reporter::new(config, CapabilityAuthority::fixed(ALL_CAPS));

        let path_for_server = path.to_string_lossy().to_string();
        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 30).await;
            let _ = handshake_collect_system_info(&mut ws).await;

            send_server_msg(
                &mut ws,
                &ServerMessage::FileWrite {
                    msg_id: "fw-1".to_string(),
                    path: path_for_server.clone(),
                    content: "aGVsbG8gZnJvbSB3cw==".to_string(),
                },
            )
            .await;
            let write_reply = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileOpResult { msg_id, .. } if msg_id == "fw-1")
            })
            .await;
            assert!(matches!(
                write_reply,
                AgentMessage::FileOpResult {
                    success: true,
                    error: None,
                    ..
                }
            ));

            send_server_msg(
                &mut ws,
                &ServerMessage::FileRead {
                    msg_id: "fr-1".to_string(),
                    path: path_for_server,
                    max_size: 1024,
                },
            )
            .await;
            let read_reply = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileReadResult { msg_id, .. } if msg_id == "fr-1")
            })
            .await;
            assert!(matches!(
                read_reply,
                AgentMessage::FileReadResult {
                    content: Some(content),
                    error: None,
                    ..
                } if content == "aGVsbG8gZnJvbSB3cw=="
            ));

            ws.send(WsMessage::Close(None)).await.ok();
        });

        drive_e2e(&mut reporter, server, Duration::from_secs(10)).await;
        assert_eq!(std::fs::read(path).unwrap(), b"hello from ws");
    }

    #[tokio::test]
    async fn test_e2e_dispatch_file_read_rejects_path_outside_root() {
        let (listener, addr) = bind_fake_server().await;
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let outside_path = outside.path().join("secret.txt");
        std::fs::write(&outside_path, b"secret").unwrap();

        let state = tempfile::tempdir().unwrap();
        let mut config = e2e_config(&addr, state.path());
        config.file = enabled_file_cfg(root.path());
        let mut reporter = Reporter::new(config, CapabilityAuthority::fixed(ALL_CAPS));

        let outside_path = outside_path.to_string_lossy().to_string();
        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 30).await;
            let _ = handshake_collect_system_info(&mut ws).await;

            send_server_msg(
                &mut ws,
                &ServerMessage::FileRead {
                    msg_id: "fr-outside".to_string(),
                    path: outside_path,
                    max_size: 1024,
                },
            )
            .await;
            let reply = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileReadResult { msg_id, .. } if msg_id == "fr-outside")
            })
            .await;
            assert!(matches!(
                reply,
                AgentMessage::FileReadResult {
                    content: None,
                    error: Some(error),
                    ..
                } if error.contains("outside allowed root paths")
            ));

            ws.send(WsMessage::Close(None)).await.ok();
        });

        drive_e2e(&mut reporter, server, Duration::from_secs(10)).await;
    }

    #[tokio::test]
    async fn test_e2e_dispatch_file_upload_persists_complete_payload() {
        let (listener, addr) = bind_fake_server().await;
        let root = tempfile::tempdir().unwrap();
        let destination = root.path().join("uploaded.bin");

        let state = tempfile::tempdir().unwrap();
        let mut config = e2e_config(&addr, state.path());
        config.file = enabled_file_cfg(root.path());
        let mut reporter = Reporter::new(config, CapabilityAuthority::fixed(ALL_CAPS));

        let destination_for_server = destination.to_string_lossy().to_string();
        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 30).await;
            let _ = handshake_collect_system_info(&mut ws).await;

            send_server_msg(
                &mut ws,
                &ServerMessage::FileUploadStart {
                    transfer_id: "up-complete".to_string(),
                    path: destination_for_server,
                    size: 8,
                },
            )
            .await;
            let initial_ack = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileUploadAck { transfer_id, offset: 0 } if transfer_id == "up-complete")
            })
            .await;
            assert!(matches!(
                initial_ack,
                AgentMessage::FileUploadAck { offset: 0, .. }
            ));

            send_server_msg(
                &mut ws,
                &ServerMessage::FileUploadChunk {
                    transfer_id: "up-complete".to_string(),
                    offset: 0,
                    data: "dXBsb2FkZWQ=".to_string(),
                },
            )
            .await;
            let chunk_ack = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileUploadAck { transfer_id, offset: 8 } if transfer_id == "up-complete")
            })
            .await;
            assert!(matches!(
                chunk_ack,
                AgentMessage::FileUploadAck { offset: 8, .. }
            ));

            send_server_msg(
                &mut ws,
                &ServerMessage::FileUploadEnd {
                    transfer_id: "up-complete".to_string(),
                },
            )
            .await;
            let complete = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileUploadComplete { transfer_id } if transfer_id == "up-complete")
            })
            .await;
            assert!(matches!(complete, AgentMessage::FileUploadComplete { .. }));

            ws.send(WsMessage::Close(None)).await.ok();
        });

        drive_e2e(&mut reporter, server, Duration::from_secs(10)).await;
        assert_eq!(std::fs::read(destination).unwrap(), b"uploaded");
    }

    #[tokio::test]
    async fn test_e2e_dispatch_file_crud_lifecycle() {
        let (listener, addr) = bind_fake_server().await;
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source.txt");
        let destination = root.path().join("destination.txt");
        let directory = root.path().join("nested");
        std::fs::write(&source, b"move me").unwrap();

        let state = tempfile::tempdir().unwrap();
        let mut config = e2e_config(&addr, state.path());
        config.file = enabled_file_cfg(root.path());
        let mut reporter = Reporter::new(config, CapabilityAuthority::fixed(ALL_CAPS));

        let root_path = root.path().to_string_lossy().to_string();
        let source_path = source.to_string_lossy().to_string();
        let destination_path = destination.to_string_lossy().to_string();
        let directory_path = directory.to_string_lossy().to_string();
        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 30).await;
            let _ = handshake_collect_system_info(&mut ws).await;

            send_server_msg(
                &mut ws,
                &ServerMessage::FileMkdir {
                    msg_id: "mkdir-1".to_string(),
                    path: directory_path,
                },
            )
            .await;
            let mkdir_reply = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileOpResult { msg_id, .. } if msg_id == "mkdir-1")
            })
            .await;
            assert!(matches!(
                mkdir_reply,
                AgentMessage::FileOpResult {
                    success: true,
                    error: None,
                    ..
                }
            ));

            send_server_msg(
                &mut ws,
                &ServerMessage::FileList {
                    msg_id: "list-1".to_string(),
                    path: root_path,
                },
            )
            .await;
            let list_reply = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileListResult { msg_id, .. } if msg_id == "list-1")
            })
            .await;
            match list_reply {
                AgentMessage::FileListResult {
                    entries,
                    error: None,
                    ..
                } => {
                    assert!(entries.iter().any(|entry| entry.name == "nested"));
                    assert!(entries.iter().any(|entry| entry.name == "source.txt"));
                }
                other => panic!("expected successful FileListResult, got {other:?}"),
            }

            send_server_msg(
                &mut ws,
                &ServerMessage::FileStat {
                    msg_id: "stat-1".to_string(),
                    path: source_path.clone(),
                },
            )
            .await;
            let stat_reply = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileStatResult { msg_id, .. } if msg_id == "stat-1")
            })
            .await;
            assert!(matches!(
                stat_reply,
                AgentMessage::FileStatResult {
                    entry: Some(entry),
                    error: None,
                    ..
                } if entry.name == "source.txt" && entry.size == 7
            ));

            send_server_msg(
                &mut ws,
                &ServerMessage::FileMove {
                    msg_id: "move-1".to_string(),
                    from: source_path,
                    to: destination_path.clone(),
                },
            )
            .await;
            let move_reply = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileOpResult { msg_id, .. } if msg_id == "move-1")
            })
            .await;
            assert!(matches!(
                move_reply,
                AgentMessage::FileOpResult { success: true, .. }
            ));

            send_server_msg(
                &mut ws,
                &ServerMessage::FileDelete {
                    msg_id: "delete-1".to_string(),
                    path: destination_path,
                    recursive: false,
                },
            )
            .await;
            let delete_reply = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileOpResult { msg_id, .. } if msg_id == "delete-1")
            })
            .await;
            assert!(matches!(
                delete_reply,
                AgentMessage::FileOpResult { success: true, .. }
            ));

            ws.send(WsMessage::Close(None)).await.ok();
        });

        drive_e2e(&mut reporter, server, Duration::from_secs(10)).await;
        assert!(directory.is_dir());
        assert!(!source.exists());
        assert!(!destination.exists());
    }

    #[tokio::test]
    async fn test_e2e_dispatch_file_errors_are_typed_and_connection_survives() {
        let (listener, addr) = bind_fake_server().await;
        let root = tempfile::tempdir().unwrap();
        let existing = root.path().join("existing.txt");
        let missing = root.path().join("missing.txt");
        let destination = root.path().join("destination.txt");
        std::fs::write(&existing, b"unchanged").unwrap();

        let state = tempfile::tempdir().unwrap();
        let mut config = e2e_config(&addr, state.path());
        config.file = enabled_file_cfg(root.path());
        let mut reporter = Reporter::new(config, CapabilityAuthority::fixed(ALL_CAPS));

        let existing_path = existing.to_string_lossy().to_string();
        let missing_path = missing.to_string_lossy().to_string();
        let destination_path = destination.to_string_lossy().to_string();
        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 30).await;
            let _ = handshake_collect_system_info(&mut ws).await;

            send_server_msg(
                &mut ws,
                &ServerMessage::FileStat {
                    msg_id: "stat-missing".to_string(),
                    path: missing_path.clone(),
                },
            )
            .await;
            let stat_error = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileStatResult { msg_id, .. } if msg_id == "stat-missing")
            })
            .await;
            assert!(matches!(
                stat_error,
                AgentMessage::FileStatResult {
                    entry: None,
                    error: Some(error),
                    ..
                } if error.contains("Cannot resolve path")
            ));

            send_server_msg(
                &mut ws,
                &ServerMessage::FileList {
                    msg_id: "list-file".to_string(),
                    path: existing_path.clone(),
                },
            )
            .await;
            let list_error = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileListResult { msg_id, .. } if msg_id == "list-file")
            })
            .await;
            assert!(matches!(
                list_error,
                AgentMessage::FileListResult {
                    entries,
                    error: Some(error),
                    ..
                } if entries.is_empty() && !error.is_empty()
            ));

            send_server_msg(
                &mut ws,
                &ServerMessage::FileWrite {
                    msg_id: "write-invalid".to_string(),
                    path: existing_path.clone(),
                    content: "not-base64!".to_string(),
                },
            )
            .await;
            let write_error = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileOpResult { msg_id, .. } if msg_id == "write-invalid")
            })
            .await;
            assert!(matches!(
                write_error,
                AgentMessage::FileOpResult {
                    success: false,
                    error: Some(error),
                    ..
                } if error.contains("Invalid base64 content")
            ));

            send_server_msg(
                &mut ws,
                &ServerMessage::FileMove {
                    msg_id: "move-missing".to_string(),
                    from: missing_path,
                    to: destination_path,
                },
            )
            .await;
            let move_error = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileOpResult { msg_id, .. } if msg_id == "move-missing")
            })
            .await;
            assert!(matches!(
                move_error,
                AgentMessage::FileOpResult {
                    success: false,
                    error: Some(error),
                    ..
                } if error.contains("Cannot resolve path")
            ));

            send_server_msg(
                &mut ws,
                &ServerMessage::FileStat {
                    msg_id: "stat-after-errors".to_string(),
                    path: existing_path,
                },
            )
            .await;
            let stat_success = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileStatResult { msg_id, .. } if msg_id == "stat-after-errors")
            })
            .await;
            assert!(matches!(
                stat_success,
                AgentMessage::FileStatResult {
                    entry: Some(entry),
                    error: None,
                    ..
                } if entry.name == "existing.txt"
            ));

            ws.send(WsMessage::Close(None)).await.ok();
        });

        drive_e2e(&mut reporter, server, Duration::from_secs(10)).await;
        assert_eq!(std::fs::read(existing).unwrap(), b"unchanged");
        assert!(!destination.exists());
    }

    #[tokio::test]
    async fn test_e2e_dispatch_file_upload_bad_offset_aborts_and_allows_retry() {
        let (listener, addr) = bind_fake_server().await;
        let root = tempfile::tempdir().unwrap();
        let destination = root.path().join("retry.bin");

        let state = tempfile::tempdir().unwrap();
        let mut config = e2e_config(&addr, state.path());
        config.file = enabled_file_cfg(root.path());
        let mut reporter = Reporter::new(config, CapabilityAuthority::fixed(ALL_CAPS));

        let destination_for_server = destination.to_string_lossy().to_string();
        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 30).await;
            let _ = handshake_collect_system_info(&mut ws).await;

            send_server_msg(
                &mut ws,
                &ServerMessage::FileUploadStart {
                    transfer_id: "up-retry".to_string(),
                    path: destination_for_server.clone(),
                    size: 1,
                },
            )
            .await;
            let _ = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileUploadAck { transfer_id, offset: 0 } if transfer_id == "up-retry")
            })
            .await;

            send_server_msg(
                &mut ws,
                &ServerMessage::FileUploadChunk {
                    transfer_id: "up-retry".to_string(),
                    offset: 1,
                    data: "eA==".to_string(),
                },
            )
            .await;
            let error_reply = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileUploadError { transfer_id, .. } if transfer_id == "up-retry")
            })
            .await;
            assert!(matches!(
                error_reply,
                AgentMessage::FileUploadError { error, .. }
                    if error.contains("Unexpected upload offset")
            ));

            send_server_msg(
                &mut ws,
                &ServerMessage::FileUploadStart {
                    transfer_id: "up-retry".to_string(),
                    path: destination_for_server,
                    size: 1,
                },
            )
            .await;
            let retry_ack = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileUploadAck { transfer_id, offset: 0 } if transfer_id == "up-retry")
            })
            .await;
            assert!(matches!(
                retry_ack,
                AgentMessage::FileUploadAck { offset: 0, .. }
            ));

            send_server_msg(
                &mut ws,
                &ServerMessage::FileUploadChunk {
                    transfer_id: "up-retry".to_string(),
                    offset: 0,
                    data: "eA==".to_string(),
                },
            )
            .await;
            let _ = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileUploadAck { transfer_id, offset: 1 } if transfer_id == "up-retry")
            })
            .await;
            send_server_msg(
                &mut ws,
                &ServerMessage::FileUploadEnd {
                    transfer_id: "up-retry".to_string(),
                },
            )
            .await;
            let _ = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileUploadComplete { transfer_id } if transfer_id == "up-retry")
            })
            .await;

            ws.send(WsMessage::Close(None)).await.ok();
        });

        drive_e2e(&mut reporter, server, Duration::from_secs(10)).await;
        assert_eq!(std::fs::read(destination).unwrap(), b"x");
    }

    #[tokio::test]
    async fn test_e2e_dispatch_file_download_streams_complete_payload() {
        let (listener, addr) = bind_fake_server().await;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("download.bin");
        std::fs::write(&path, b"download").unwrap();

        let state = tempfile::tempdir().unwrap();
        let mut config = e2e_config(&addr, state.path());
        config.file = enabled_file_cfg(root.path());
        let mut reporter = Reporter::new(config, CapabilityAuthority::fixed(ALL_CAPS));

        let path = path.to_string_lossy().to_string();
        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 30).await;
            let _ = handshake_collect_system_info(&mut ws).await;

            send_server_msg(
                &mut ws,
                &ServerMessage::FileDownloadStart {
                    transfer_id: "down-1".to_string(),
                    path,
                },
            )
            .await;
            let ready = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileDownloadReady { transfer_id, .. } if transfer_id == "down-1")
            })
            .await;
            assert!(matches!(
                ready,
                AgentMessage::FileDownloadReady { size: 8, .. }
            ));

            let chunk = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileDownloadChunk { transfer_id, .. } if transfer_id == "down-1")
            })
            .await;
            assert!(matches!(
                chunk,
                AgentMessage::FileDownloadChunk {
                    offset: 0,
                    data,
                    ..
                } if data == "ZG93bmxvYWQ="
            ));

            let end = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileDownloadEnd { transfer_id } if transfer_id == "down-1")
            })
            .await;
            assert!(matches!(end, AgentMessage::FileDownloadEnd { .. }));

            ws.send(WsMessage::Close(None)).await.ok();
        });

        drive_e2e(&mut reporter, server, Duration::from_secs(10)).await;
    }

    #[tokio::test]
    async fn test_e2e_dispatch_file_download_missing_path_returns_error() {
        let (listener, addr) = bind_fake_server().await;
        let root = tempfile::tempdir().unwrap();

        let state = tempfile::tempdir().unwrap();
        let mut config = e2e_config(&addr, state.path());
        config.file = enabled_file_cfg(root.path());
        let mut reporter = Reporter::new(config, CapabilityAuthority::fixed(ALL_CAPS));

        let missing_path = root
            .path()
            .join("missing.bin")
            .to_string_lossy()
            .to_string();
        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 30).await;
            let _ = handshake_collect_system_info(&mut ws).await;

            send_server_msg(
                &mut ws,
                &ServerMessage::FileDownloadStart {
                    transfer_id: "down-missing".to_string(),
                    path: missing_path,
                },
            )
            .await;
            let error = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileDownloadError { transfer_id, .. } if transfer_id == "down-missing")
            })
            .await;
            assert!(matches!(
                error,
                AgentMessage::FileDownloadError { error, .. }
                    if error.contains("Cannot resolve path")
            ));

            ws.send(WsMessage::Close(None)).await.ok();
        });

        drive_e2e(&mut reporter, server, Duration::from_secs(10)).await;
    }

    #[tokio::test]
    async fn test_e2e_dispatch_file_upload_oversize_rejection_allows_retry() {
        let (listener, addr) = bind_fake_server().await;
        let root = tempfile::tempdir().unwrap();
        let destination = root.path().join("size-retry.bin");

        let state = tempfile::tempdir().unwrap();
        let mut config = e2e_config(&addr, state.path());
        config.file = enabled_file_cfg(root.path());
        config.file.max_file_size = 1;
        let mut reporter = Reporter::new(config, CapabilityAuthority::fixed(ALL_CAPS));

        let destination_for_server = destination.to_string_lossy().to_string();
        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 30).await;
            let _ = handshake_collect_system_info(&mut ws).await;

            send_server_msg(
                &mut ws,
                &ServerMessage::FileUploadStart {
                    transfer_id: "up-size".to_string(),
                    path: destination_for_server.clone(),
                    size: 2,
                },
            )
            .await;
            let rejection = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileUploadError { transfer_id, .. } if transfer_id == "up-size")
            })
            .await;
            assert!(matches!(
                rejection,
                AgentMessage::FileUploadError { error, .. }
                    if error.contains("exceeds max_file_size")
            ));

            send_server_msg(
                &mut ws,
                &ServerMessage::FileUploadStart {
                    transfer_id: "up-size".to_string(),
                    path: destination_for_server,
                    size: 1,
                },
            )
            .await;
            let retry = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileUploadAck { transfer_id, offset: 0 } if transfer_id == "up-size")
            })
            .await;
            assert!(matches!(
                retry,
                AgentMessage::FileUploadAck { offset: 0, .. }
            ));

            send_server_msg(
                &mut ws,
                &ServerMessage::FileUploadChunk {
                    transfer_id: "up-size".to_string(),
                    offset: 0,
                    data: "eA==".to_string(),
                },
            )
            .await;
            let _ = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileUploadAck { transfer_id, offset: 1 } if transfer_id == "up-size")
            })
            .await;
            send_server_msg(
                &mut ws,
                &ServerMessage::FileUploadEnd {
                    transfer_id: "up-size".to_string(),
                },
            )
            .await;
            let _ = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileUploadComplete { transfer_id } if transfer_id == "up-size")
            })
            .await;

            ws.send(WsMessage::Close(None)).await.ok();
        });

        drive_e2e(&mut reporter, server, Duration::from_secs(10)).await;
        assert_eq!(std::fs::read(destination).unwrap(), b"x");
    }

    #[tokio::test]
    async fn test_e2e_dispatch_file_upload_incomplete_finish_allows_retry() {
        let (listener, addr) = bind_fake_server().await;
        let root = tempfile::tempdir().unwrap();
        let destination = root.path().join("finish-retry.bin");

        let state = tempfile::tempdir().unwrap();
        let mut config = e2e_config(&addr, state.path());
        config.file = enabled_file_cfg(root.path());
        let mut reporter = Reporter::new(config, CapabilityAuthority::fixed(ALL_CAPS));

        let destination_for_server = destination.to_string_lossy().to_string();
        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 30).await;
            let _ = handshake_collect_system_info(&mut ws).await;

            send_server_msg(
                &mut ws,
                &ServerMessage::FileUploadStart {
                    transfer_id: "up-finish".to_string(),
                    path: destination_for_server.clone(),
                    size: 2,
                },
            )
            .await;
            let _ = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileUploadAck { transfer_id, offset: 0 } if transfer_id == "up-finish")
            })
            .await;
            send_server_msg(
                &mut ws,
                &ServerMessage::FileUploadChunk {
                    transfer_id: "up-finish".to_string(),
                    offset: 0,
                    data: "eA==".to_string(),
                },
            )
            .await;
            let _ = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileUploadAck { transfer_id, offset: 1 } if transfer_id == "up-finish")
            })
            .await;
            send_server_msg(
                &mut ws,
                &ServerMessage::FileUploadEnd {
                    transfer_id: "up-finish".to_string(),
                },
            )
            .await;
            let incomplete = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileUploadError { transfer_id, .. } if transfer_id == "up-finish")
            })
            .await;
            assert!(matches!(
                incomplete,
                AgentMessage::FileUploadError { error, .. }
                    if error.contains("Upload incomplete")
            ));

            send_server_msg(
                &mut ws,
                &ServerMessage::FileUploadStart {
                    transfer_id: "up-finish".to_string(),
                    path: destination_for_server,
                    size: 1,
                },
            )
            .await;
            let retry = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileUploadAck { transfer_id, offset: 0 } if transfer_id == "up-finish")
            })
            .await;
            assert!(matches!(
                retry,
                AgentMessage::FileUploadAck { offset: 0, .. }
            ));

            send_server_msg(
                &mut ws,
                &ServerMessage::FileUploadChunk {
                    transfer_id: "up-finish".to_string(),
                    offset: 0,
                    data: "eQ==".to_string(),
                },
            )
            .await;
            let _ = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileUploadAck { transfer_id, offset: 1 } if transfer_id == "up-finish")
            })
            .await;
            send_server_msg(
                &mut ws,
                &ServerMessage::FileUploadEnd {
                    transfer_id: "up-finish".to_string(),
                },
            )
            .await;
            let _ = read_agent_until(&mut ws, |message| {
                matches!(message, AgentMessage::FileUploadComplete { transfer_id } if transfer_id == "up-finish")
            })
            .await;

            ws.send(WsMessage::Close(None)).await.ok();
        });

        drive_e2e(&mut reporter, server, Duration::from_secs(10)).await;
        assert_eq!(std::fs::read(destination).unwrap(), b"y");
    }

    #[tokio::test]
    async fn test_e2e_dispatch_exec_denied_forwards_capability_denied() {
        // CAP_EXEC revoked: Exec is denied and the CapabilityDenied is pushed
        // onto the cmd_result channel, which the select! loop forwards over the
        // WS. This exercises the denied-Exec arm AND the cmd_result_rx
        // forwarding arm end-to-end.
        let (listener, addr) = bind_fake_server().await;
        let tmp = tempfile::tempdir().unwrap();
        let caps = ALL_CAPS & !serverbee_common::constants::CAP_EXEC;
        let mut reporter = Reporter::new(
            e2e_config(&addr, tmp.path()),
            CapabilityAuthority::fixed(caps),
        );

        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 30).await;
            let _ = handshake_collect_system_info(&mut ws).await;
            send_server_msg(
                &mut ws,
                &ServerMessage::Exec {
                    task_id: "denied-exec".to_string(),
                    command: "true".to_string(),
                    timeout: Some(1),
                },
            )
            .await;
            let denied = read_agent_until(&mut ws, |m| {
                matches!(m, AgentMessage::CapabilityDenied { capability, .. } if capability == "exec")
            })
            .await;
            ws.send(WsMessage::Close(None)).await.ok();
            denied
        });

        let denied = drive_e2e(&mut reporter, server, Duration::from_secs(10)).await;
        match denied {
            AgentMessage::CapabilityDenied {
                msg_id,
                capability,
                reason,
                ..
            } => {
                assert_eq!(msg_id, Some("denied-exec".to_string()));
                assert_eq!(capability, "exec");
                assert_eq!(reason, CapabilityDeniedReason::AgentCapabilityDisabled);
            }
            other => panic!("expected CapabilityDenied, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_e2e_dispatch_upgrade_denied_writes_capability_denied_to_ws() {
        // CAP_UPGRADE revoked: Upgrade is denied with a CapabilityDenied written
        // DIRECTLY to the WS sink (not via the cmd channel, unlike Exec).
        let (listener, addr) = bind_fake_server().await;
        let tmp = tempfile::tempdir().unwrap();
        let caps = ALL_CAPS & !serverbee_common::constants::CAP_UPGRADE;
        let mut reporter = Reporter::new(
            e2e_config(&addr, tmp.path()),
            CapabilityAuthority::fixed(caps),
        );

        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 30).await;
            let _ = handshake_collect_system_info(&mut ws).await;
            send_server_msg(
                &mut ws,
                &ServerMessage::Upgrade {
                    version: "9.9.9".to_string(),
                    download_url: String::new(),
                    sha256: String::new(),
                    job_id: Some("up-job".to_string()),
                },
            )
            .await;
            let denied = read_agent_until(&mut ws, |m| {
                matches!(m, AgentMessage::CapabilityDenied { capability, .. } if capability == "upgrade")
            })
            .await;
            ws.send(WsMessage::Close(None)).await.ok();
            denied
        });

        let denied = drive_e2e(&mut reporter, server, Duration::from_secs(10)).await;
        match denied {
            AgentMessage::CapabilityDenied {
                capability, reason, ..
            } => {
                assert_eq!(capability, "upgrade");
                assert_eq!(reason, CapabilityDeniedReason::AgentCapabilityDisabled);
            }
            other => panic!("expected CapabilityDenied, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_e2e_dispatch_traceroute_invalid_target_forwards_error_update() {
        // Capability present but the target fails validation: a completed
        // TracerouteRoundUpdate carrying an error is pushed onto the cmd_result
        // channel and forwarded over the WS. No traceroute subprocess spawns.
        let (listener, addr) = bind_fake_server().await;
        let tmp = tempfile::tempdir().unwrap();
        let mut reporter = Reporter::new(
            e2e_config(&addr, tmp.path()),
            CapabilityAuthority::fixed(ALL_CAPS),
        );

        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 30).await;
            let _ = handshake_collect_system_info(&mut ws).await;
            send_raw_text(
                &mut ws,
                r#"{"type":"traceroute","request_id":"tr-bad","target":"bad target; rm -rf","max_hops":30}"#,
            )
            .await;
            let update = read_agent_until(&mut ws, |m| {
                matches!(m, AgentMessage::TracerouteRoundUpdate { request_id, .. } if request_id == "tr-bad")
            })
            .await;
            ws.send(WsMessage::Close(None)).await.ok();
            update
        });

        let update = drive_e2e(&mut reporter, server, Duration::from_secs(10)).await;
        match update {
            AgentMessage::TracerouteRoundUpdate {
                request_id,
                completed,
                error,
                ..
            } => {
                assert_eq!(request_id, "tr-bad");
                assert!(completed);
                assert!(error.is_some(), "invalid target must carry an error");
            }
            other => panic!("expected TracerouteRoundUpdate, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_e2e_dispatch_unparseable_text_is_ignored_then_loop_survives() {
        // A non-JSON / unknown-variant text frame is swallowed by the
        // dispatcher (parse error -> Ok with no output). The loop must keep
        // running, proven by a subsequent Ping->Pong.
        let (listener, addr) = bind_fake_server().await;
        let tmp = tempfile::tempdir().unwrap();
        let mut reporter = Reporter::new(
            e2e_config(&addr, tmp.path()),
            CapabilityAuthority::fixed(ALL_CAPS),
        );

        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 30).await;
            let _ = handshake_collect_system_info(&mut ws).await;
            send_raw_text(&mut ws, "definitely not json").await;
            send_raw_text(&mut ws, r#"{"type":"does_not_exist"}"#).await;
            send_server_msg(&mut ws, &ServerMessage::Ping).await;
            let pong = read_agent_until(&mut ws, |m| matches!(m, AgentMessage::Pong)).await;
            ws.send(WsMessage::Close(None)).await.ok();
            pong
        });

        let pong = drive_e2e(&mut reporter, server, Duration::from_secs(10)).await;
        assert!(matches!(pong, AgentMessage::Pong));
    }

    // ----------------------------------------------------------------------
    // perform_upgrade / rollback_and_restart_candidate — the guard rails that
    // reject a request before any network or filesystem work happens.
    // ----------------------------------------------------------------------

    /// Run `perform_upgrade` against a config that must be rejected locally,
    /// and return the error text carried by the emitted `UpgradeResult`.
    async fn upgrade_rejection_reason(version: &str, upgrade_cfg: UpgradeConfig) -> String {
        let (tx, mut rx) = mpsc::channel::<AgentMessage>(4);
        let result = perform_upgrade(version, &upgrade_cfg, Some("job-x".to_string()), tx).await;
        assert!(result.is_err(), "upgrade should have been rejected");

        match rx.recv().await.expect("progress message expected") {
            AgentMessage::UpgradeProgress { stage, .. } => {
                assert_eq!(stage, UpgradeStage::Downloading);
            }
            other => panic!("expected UpgradeProgress, got {other:?}"),
        }
        match rx.recv().await.expect("failure message expected") {
            AgentMessage::UpgradeResult {
                job_id,
                target_version,
                stage,
                error,
                ..
            } => {
                assert_eq!(job_id, Some("job-x".to_string()));
                assert_eq!(target_version, version);
                assert_eq!(stage, UpgradeStage::Downloading);
                error
            }
            other => panic!("expected UpgradeResult, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_perform_upgrade_rejects_downgrade_and_bad_source() {
        // Same version as the running agent: not strictly greater, so refused.
        let error = upgrade_rejection_reason(
            serverbee_common::constants::VERSION,
            UpgradeConfig::default(),
        )
        .await;
        assert!(
            error.contains("anti-downgrade"),
            "unexpected error: {error}"
        );

        // A malformed certificate pin is rejected before any client is built.
        let error = upgrade_rejection_reason(
            "999.0.0",
            UpgradeConfig {
                release_cert_spki_sha256: "not-a-valid-pin".to_string(),
                ..UpgradeConfig::default()
            },
        )
        .await;
        assert!(
            error.contains("invalid SPKI pin"),
            "unexpected error: {error}"
        );

        // A plaintext release source never reaches the network.
        let error = upgrade_rejection_reason(
            "999.0.0",
            UpgradeConfig {
                release_repo_url: "http://example.invalid/releases".to_string(),
                ..UpgradeConfig::default()
            },
        )
        .await;
        assert!(error.contains("derive url"), "unexpected error: {error}");
        assert!(error.contains("https"), "unexpected error: {error}");
    }

    #[tokio::test]
    async fn test_rollback_and_restart_candidate_reports_failure_when_rollback_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let current_exe = tmp.path().join("agent");
        std::fs::write(&current_exe, "candidate").unwrap();
        // No backup file exists, so the rollback itself fails and the function
        // reports instead of restarting the process.
        let backup_path = tmp.path().join("agent.bak");

        let (tx, mut rx) = mpsc::channel::<AgentMessage>(4);
        let result = rollback_and_restart_candidate(
            &current_exe,
            &backup_path,
            &tx,
            Some("job-rollback".to_string()),
            "2.0.0",
            "candidate missed the 90s startup health window".to_string(),
        )
        .await;
        let error = result.expect_err("rollback without a backup must fail");
        assert!(
            error.to_string().contains("rollback also failed"),
            "unexpected error: {error}"
        );

        match rx.recv().await.expect("failure message expected") {
            AgentMessage::UpgradeResult {
                job_id,
                target_version,
                stage,
                error,
                backup_path: reported_backup,
                ..
            } => {
                assert_eq!(job_id, Some("job-rollback".to_string()));
                assert_eq!(target_version, "2.0.0");
                assert_eq!(stage, UpgradeStage::Restarting);
                assert!(
                    error.contains("startup health window"),
                    "the original reason should be preserved, got: {error}"
                );
                assert!(
                    error.contains("upgrade backup is missing"),
                    "the rollback failure should be surfaced, got: {error}"
                );
                assert_eq!(
                    reported_backup,
                    Some(backup_path.display().to_string()),
                    "operators need the backup path to recover by hand"
                );
            }
            other => panic!("expected UpgradeResult, got {other:?}"),
        }
    }
    #[cfg(unix)]
    struct ReporterChildGuard(u32, std::cell::Cell<bool>);

    #[cfg(unix)]
    impl ReporterChildGuard {
        fn assert_reaped(&self) {
            // ESRCH proves the shell is gone (even zombies return 0 to kill(0)).
            // ECHILD proves production already waited for it, rather than
            // leaving a zombie for the test to reap. Allow a brief window for
            // close()'s background blocking reaper task to finish waitpid.
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            let mut alive = unsafe { libc::kill(self.0 as libc::pid_t, 0) };
            while alive == 0 && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
                alive = unsafe { libc::kill(self.0 as libc::pid_t, 0) };
            }
            assert_eq!(alive, -1, "old Reporter shell must have exited");
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ESRCH)
            );
            let mut status = 0;
            let waited =
                unsafe { libc::waitpid(self.0 as libc::pid_t, &mut status, libc::WNOHANG) };
            assert_eq!(
                waited, -1,
                "production must reap the old child, not this assertion"
            );
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ECHILD)
            );
            self.1.set(true);
        }
    }

    #[cfg(unix)]
    impl Drop for ReporterChildGuard {
        fn drop(&mut self) {
            if self.1.get() {
                return;
            }
            // Only kill a PID that is still our unreaped child. A completed
            // production wait must never let cleanup target a reused PID.
            unsafe {
                let mut status = 0;
                if libc::waitpid(self.0 as libc::pid_t, &mut status, libc::WNOHANG) == 0 {
                    libc::kill(self.0 as libc::pid_t, libc::SIGKILL);
                    libc::waitpid(self.0 as libc::pid_t, &mut status, 0);
                }
            }
        }
    }

    #[cfg(unix)]
    async fn reporter_fault_welcome(ws: &mut ServerWs) {
        send_server_msg(
            ws,
            &ServerMessage::Welcome {
                server_id: "fake-server".into(),
                capability_event_ack: true,
                protocol_version: serverbee_common::constants::PROTOCOL_VERSION,
                report_interval: 1,
                capabilities: None,
            },
        )
        .await;
        handshake_collect_system_info(ws).await;
    }

    #[cfg(unix)]
    fn reporter_fault_shell() -> crate::terminal::TerminalTestShell {
        crate::terminal::TerminalTestShell {
            executable: "/bin/sh",
            child_pid: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        }
    }

    #[cfg(unix)]
    async fn open_reporter_fault_pty(
        ws: &mut ServerWs,
        pid_file: &std::path::Path,
        shell: &crate::terminal::TerminalTestShell,
    ) -> ReporterChildGuard {
        use base64::{Engine, engine::general_purpose::STANDARD};
        send_server_msg(
            ws,
            &ServerMessage::TerminalOpen {
                session_id: "journal-fault-pty".into(),
                rows: 24,
                cols: 80,
            },
        )
        .await;
        read_agent_until(ws, |message| {
            matches!(message, AgentMessage::TerminalStarted { session_id }
            if session_id == "journal-fault-pty")
        })
        .await;
        // This PID comes from the actual portable_pty child stored by the
        // connection, not from an input command or a nested shell's output.
        let child_pid = shell.child_pid.load(std::sync::atomic::Ordering::SeqCst);
        assert!(
            child_pid > 0,
            "TerminalManager must publish its owned child PID"
        );
        let mut status = 0;
        assert_eq!(
            unsafe { libc::waitpid(child_pid as libc::pid_t, &mut status, libc::WNOHANG) },
            0,
            "the top-level PTY shell must be our live, waitable child"
        );
        let child = ReporterChildGuard(child_pid, std::cell::Cell::new(false));
        let quoted_path = format!(
            "'{}'",
            pid_file.display().to_string().replace('\'', "'\\''")
        );
        // Ignoring HUP makes dropping the master insufficient. Cleanup must
        // explicitly kill AND wait for this real shell process.
        let input = format!("trap '' HUP; printf '%s' \"$$\" > {quoted_path}\n");
        send_server_msg(
            ws,
            &ServerMessage::TerminalInput {
                session_id: "journal-fault-pty".into(),
                data: STANDARD.encode(input),
            },
        )
        .await;
        let pid = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(text) = std::fs::read_to_string(pid_file)
                    && let Ok(pid) = text.trim().parse::<u32>()
                {
                    return pid;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("actual PTY publishes its shell PID");
        assert_eq!(
            unsafe { libc::kill(pid as libc::pid_t, 0) },
            0,
            "real shell is running"
        );
        assert_eq!(
            pid, child.0,
            "POSIX shell PID must match the actual top-level PTY child"
        );
        assert_eq!(unsafe { libc::kill(pid as libc::pid_t, libc::SIGHUP) }, 0);
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(
            unsafe { libc::waitpid(pid as libc::pid_t, &mut status, libc::WNOHANG) },
            0,
            "the actual child must resist HUP until production explicitly closes it"
        );
        child
    }

    #[cfg(unix)]
    async fn grant_reporter_fault_terminal(path: &std::path::Path) {
        use crate::capability_grants::store::{CapabilityGrantStore, GrantRecord};
        let now = chrono::Utc::now().timestamp();
        let mut store = CapabilityGrantStore::load(path);
        store.upsert(
            GrantRecord {
                cap: "terminal".into(),
                granted_at: now,
                expires_at: now + 3600,
                granted_by: "root".into(),
                reason: Some("real Reporter fault test".into()),
            },
            now,
        );
        store.flush().unwrap();
    }

    #[cfg(unix)]
    async fn reporter_original_grant(ws: &mut ServerWs) -> AgentMessage {
        read_agent_until(ws, |message| matches!(message, AgentMessage::CapabilitiesChanged { changes, .. }
            if changes.iter().any(|change| change.cap == "terminal"
                && matches!(change.action, serverbee_common::protocol::CapabilityChangeAction::Granted)))).await
    }

    #[cfg(unix)]
    async fn exercise_reporter_journal_pty_fault(ack_failure: bool) {
        use crate::capability_grants::store::{CapabilityGrantStore, GrantRecord};
        use serverbee_common::constants::{CAP_DEFAULT, CAP_TERMINAL};
        let (listener, addr) = bind_fake_server().await;
        let directory = tempfile::tempdir().unwrap();
        let config = e2e_config(&addr, directory.path());
        let path = config.capabilities.grants_path();
        let authority = CapabilityAuthority::new(CAP_DEFAULT, path.clone());
        let authority_loop = tokio::spawn(Arc::clone(&authority).run(Duration::from_millis(20)));
        let mut reporter = Reporter::new(config, Arc::clone(&authority));
        let shell = reporter_fault_shell();
        reporter.test_terminal_shell = Some(shell.clone());
        let source = Arc::clone(&authority);
        let mut server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            reporter_fault_welcome(&mut ws).await;
            grant_reporter_fault_terminal(&path).await;
            let original = reporter_original_grant(&mut ws).await;
            let AgentMessage::CapabilitiesChanged {
                msg_id,
                occurred_at,
                changes,
                ..
            } = &original
            else {
                panic!("expected original grant");
            };
            let original_id = msg_id.clone();
            let original_time = *occurred_at;
            assert!(
                original_time.is_some(),
                "modern source carries its original event time"
            );
            let original_changes = serde_json::to_value(changes).unwrap();
            let child =
                open_reporter_fault_pty(&mut ws, &path.with_extension("shell.pid"), &shell).await;
            let fault = path.with_extension("events.tmp");
            std::fs::create_dir(&fault).unwrap();
            if ack_failure {
                send_server_msg(
                    &mut ws,
                    &ServerMessage::Ack {
                        msg_id: original_id.clone(),
                    },
                )
                .await;
            } else {
                let now = chrono::Utc::now().timestamp();
                let mut store = CapabilityGrantStore::load(&path);
                store.upsert(
                    GrantRecord {
                        cap: "file".into(),
                        granted_at: now,
                        expires_at: now + 3600,
                        granted_by: "root".into(),
                        reason: None,
                    },
                    now,
                );
                store.flush().unwrap();
                tokio::time::timeout(Duration::from_secs(5), async {
                    while source.pending_events().is_ok() {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .expect("real authority tick leaves a dirty journal");
            }
            // Keep the fault active beyond a production retry tick. Reports and
            // Ping/Pong still use this SAME connection; errors cannot escape it.
            tokio::time::sleep(Duration::from_millis(3200)).await;
            send_server_msg(&mut ws, &ServerMessage::Ping).await;
            read_agent_until(&mut ws, |message| matches!(message, AgentMessage::Pong)).await;
            assert_eq!(
                unsafe { libc::kill(child.0 as libc::pid_t, 0) },
                0,
                "journal errors must not strand a live session by abandoning its runtime"
            );
            if ack_failure {
                assert!(
                    source
                        .pending_events()
                        .unwrap()
                        .iter()
                        .any(|event| event.msg_id == original_id),
                    "Failed Ack deletion keeps the original source queued"
                );
                ws.close(None).await.unwrap();
                // The next connection is created by the real run_with_external
                // loop. The old PTY must be reaped before that runtime begins.
                ws = accept_ws(&listener).await;
                child.assert_reaped();
                let now = chrono::Utc::now().timestamp();
                let mut store = CapabilityGrantStore::load(&path);
                store.remove("terminal", now);
                store.flush().unwrap();
                tokio::time::timeout(Duration::from_secs(5), async {
                    while source.effective() & CAP_TERMINAL != 0 {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .unwrap();
                reporter_fault_welcome(&mut ws).await;
                send_server_msg(&mut ws, &ServerMessage::Ping).await;
                read_agent_until(&mut ws, |message| matches!(message, AgentMessage::Pong)).await;
            } else {
                let now = chrono::Utc::now().timestamp();
                let mut store = CapabilityGrantStore::load(&path);
                store.remove("terminal", now);
                store.flush().unwrap();
                read_agent_until(&mut ws, |message| {
                    matches!(message,
                    AgentMessage::TerminalError { session_id, error }
                    if session_id == "journal-fault-pty" && error.contains("capability"))
                })
                .await;
                child.assert_reaped();
                ws.close(None).await.unwrap();
                ws = accept_ws(&listener).await;
                reporter_fault_welcome(&mut ws).await;
            }
            assert_eq!(source.effective() & CAP_TERMINAL, 0);
            std::fs::remove_dir(&fault).unwrap();
            let replay = reporter_original_grant(&mut ws).await;
            let AgentMessage::CapabilitiesChanged {
                msg_id,
                occurred_at,
                changes,
                capabilities,
                ..
            } = replay
            else {
                panic!("expected retained grant");
            };
            assert_eq!(msg_id, original_id);
            assert_eq!(occurred_at, original_time);
            assert_eq!(serde_json::to_value(changes).unwrap(), original_changes);
            assert_eq!(
                capabilities & CAP_TERMINAL,
                0,
                "replay cannot restore revoked authority"
            );
            let queued = source.pending_events().unwrap();
            assert!(
                queued.len() >= 2,
                "the real revocation is retained after the original grant"
            );
            let unsent_id = queued.last().unwrap().msg_id.clone();
            assert_ne!(unsent_id, msg_id);
            send_server_msg(
                &mut ws,
                &ServerMessage::Ack {
                    msg_id: unsent_id.clone(),
                },
            )
            .await;
            send_server_msg(&mut ws, &ServerMessage::Ping).await;
            read_agent_until(&mut ws, |message| matches!(message, AgentMessage::Pong)).await;
            assert!(
                source
                    .pending_events()
                    .unwrap()
                    .iter()
                    .any(|event| event.msg_id == unsent_id),
                "this connection cannot acknowledge a source it has not sent"
            );
            send_server_msg(&mut ws, &ServerMessage::Ack { msg_id }).await;
            loop {
                // FIFO Ping/Pong proves the preceding Ack was processed before
                // deciding whether to await another source frame.
                send_server_msg(&mut ws, &ServerMessage::Ping).await;
                read_agent_until(&mut ws, |message| matches!(message, AgentMessage::Pong)).await;
                let pending = source.pending_events().unwrap();
                if pending.is_empty() {
                    break;
                }
                let message = read_agent_until(&mut ws, |message| {
                    matches!(message, AgentMessage::CapabilitiesChanged { .. })
                })
                .await;
                if let AgentMessage::CapabilitiesChanged {
                    msg_id,
                    occurred_at,
                    changes,
                    capabilities,
                    ..
                } = message
                {
                    assert_eq!(msg_id, pending[0].msg_id);
                    assert_eq!(occurred_at, Some(pending[0].occurred_at));
                    assert_eq!(
                        serde_json::to_value(changes).unwrap(),
                        serde_json::to_value(&pending[0].changes).unwrap()
                    );
                    assert_eq!(capabilities & CAP_TERMINAL, 0);
                    send_server_msg(&mut ws, &ServerMessage::Ack { msg_id }).await;
                }
            }
            child.assert_reaped();
            ws.close(None).await.unwrap();
        });
        let outcome = tokio::time::timeout(Duration::from_secs(30), async {
            tokio::select! {
                result = &mut server => result,
                _ = reporter.run_with_external(None) => panic!("Reporter unexpectedly exited"),
            }
        })
        .await;
        drop(reporter);
        if !server.is_finished() {
            server.abort();
            let _ = server.await;
        }
        authority_loop.abort();
        let _ = authority_loop.await;
        outcome
            .expect("bounded real Reporter/journal/PTY scenario")
            .unwrap();
        assert!(authority.pending_events().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reporter_dirty_journal_retry_reaps_revoked_pty_and_recovers_original_event() {
        exercise_reporter_journal_pty_fault(false).await;
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reporter_ack_write_failure_keeps_source_and_reaps_pty_before_reconnect() {
        exercise_reporter_journal_pty_fault(true).await;
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reporter_startup_write_failure_preserves_duties_and_cancellation_reaps_pty() {
        use serverbee_common::constants::{CAP_DEFAULT, CAP_TERMINAL};
        let (listener, addr) = bind_fake_server().await;
        let directory = tempfile::tempdir().unwrap();
        let config = e2e_config(&addr, directory.path());
        let path = config.capabilities.grants_path();
        std::fs::create_dir(path.with_extension("events.tmp")).unwrap();
        let authority =
            CapabilityAuthority::try_new(CAP_DEFAULT | CAP_TERMINAL, path.clone()).unwrap();
        assert!(
            authority.pending_events().is_err(),
            "startup source is unpersisted"
        );
        let authority_loop = tokio::spawn(Arc::clone(&authority).run(Duration::from_millis(20)));
        let mut reporter = Reporter::new(config, Arc::clone(&authority));
        let shell = reporter_fault_shell();
        reporter.test_terminal_shell = Some(shell.clone());
        let mut server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            reporter_fault_welcome(&mut ws).await;
            let child =
                open_reporter_fault_pty(&mut ws, &path.with_extension("shell.pid"), &shell).await;
            send_server_msg(&mut ws, &ServerMessage::Ping).await;
            read_agent_until(&mut ws, |message| matches!(message, AgentMessage::Pong)).await;
            (child, ws)
        });
        let outcome = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::select! {
                result = &mut server => result.unwrap(),
                _ = reporter.run_with_external(None) => panic!("Reporter unexpectedly exited"),
            }
        })
        .await;
        // The server socket is STILL open. Dropping the reporting future is the
        // cancellation path, rather than a clean Close frame invoking shutdown.
        drop(reporter);
        if !server.is_finished() {
            server.abort();
            let _ = server.await;
        }
        authority_loop.abort();
        let _ = authority_loop.await;
        let (child, mut ws) = outcome.expect("startup duties work while journal write fails");
        child.assert_reaped();
        ws.close(None).await.ok();
        assert!(
            authority.pending_events().is_err(),
            "never claim unavailable storage is durable"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_e2e_tailscale_advertises_feature_pushes_initial_status_and_handles_get_status() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (listener, addr) = bind_fake_server().await;
        let tmp = tempfile::tempdir().unwrap();
        let sock_path = tmp.path().join("tailscaled.sock");
        let ts_listener = tokio::net::UnixListener::bind(&sock_path).unwrap();

        // Serve two LocalAPI requests: startup probe + explicit TailscaleGetStatus.
        let ts_daemon = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut stream, _) = ts_listener.accept().await.unwrap();
                let mut req = [0u8; 512];
                let _ = stream.read(&mut req).await.unwrap();
                let body = r#"{"Version":"1.78.1","BackendState":"Running","TailscaleIPs":["100.64.7.8"],"Self":{"HostName":"e2e-node","DNSName":"e2e-node.ts.net.","Online":true}}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let mut cfg = e2e_config(&addr, tmp.path());
        cfg.tailscale.socket_path = sock_path.to_string_lossy().to_string();
        let mut reporter = Reporter::new(cfg, CapabilityAuthority::fixed(ALL_CAPS));

        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 30).await;

            // 1. Healthy fast probe completes inside the grace window so
            //    SystemInfo advertises "tailscale" directly with no [] flicker.
            let sys_info = handshake_collect_system_info(&mut ws).await;
            match sys_info {
                AgentMessage::SystemInfo { info, .. } => {
                    assert!(
                        info.features.contains(&"tailscale".to_string()),
                        "SystemInfo.features must include tailscale, got {:?}",
                        info.features
                    );
                }
                other => panic!("expected SystemInfo, got {other:?}"),
            }

            // 2. Unsolicited initial TailscaleStatus (msg_id: None) arrives right after SystemInfo.
            let initial_ts = read_agent_until(&mut ws, |m| {
                matches!(m, AgentMessage::TailscaleStatus { msg_id: None, .. })
            })
            .await;
            if let AgentMessage::TailscaleStatus { status, .. } = initial_ts {
                assert_eq!(status.summary.dns_name.as_deref(), Some("e2e-node.ts.net"));
                assert_eq!(status.summary.tailscale_ips, vec!["100.64.7.8"]);
            }

            // 3. Explicit TailscaleGetStatus returns correlated TailscaleStatus.
            send_server_msg(
                &mut ws,
                &ServerMessage::TailscaleGetStatus {
                    msg_id: "req-ts-42".into(),
                },
            )
            .await;
            let reply = read_agent_until(&mut ws, |m| {
                matches!(
                    m,
                    AgentMessage::TailscaleStatus {
                        msg_id: Some(id),
                        ..
                    } if id == "req-ts-42"
                )
            })
            .await;
            assert!(matches!(reply, AgentMessage::TailscaleStatus { .. }));

            ws.send(WsMessage::Close(None)).await.ok();
        });

        run_connect_once(&mut reporter, Duration::from_secs(10))
            .await
            .expect("connect finished")
            .expect("clean exit");
        server.await.unwrap();
        ts_daemon.await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn revoking_cap_file_transition_cancels_active_upload_and_notifies_server() {
        use crate::capability_grants::store::{CapabilityGrantStore, GrantRecord};
        use serverbee_common::constants::{CAP_DEFAULT, CAP_FILE};

        let (listener, addr) = bind_fake_server().await;
        let tmp = tempfile::tempdir().unwrap();
        let files_dir = tmp.path().join("files");
        std::fs::create_dir(&files_dir).unwrap();

        let mut config = e2e_config(&addr, tmp.path());
        config.file = FileConfig {
            enabled: true,
            root_paths: vec![files_dir.to_string_lossy().to_string()],
            ..FileConfig::default()
        };

        let grants_path = config.capabilities.grants_path();
        let now = chrono::Utc::now().timestamp();
        let mut store = CapabilityGrantStore::load(&grants_path);
        store.upsert(
            GrantRecord {
                cap: "file".into(),
                granted_at: now,
                expires_at: now + 3600,
                granted_by: "root".into(),
                reason: None,
            },
            now,
        );
        store.flush().unwrap();

        let authority = CapabilityAuthority::new(CAP_DEFAULT, grants_path.clone());
        let authority_loop = tokio::spawn(Arc::clone(&authority).run(Duration::from_millis(20)));
        let mut reporter = Reporter::new(config, Arc::clone(&authority));
        let files_dir_for_server = files_dir.clone();

        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_server_msg(
                &mut ws,
                &ServerMessage::Welcome {
                    server_id: "srv-file-revoke".into(),
                    report_interval: 3600,
                    protocol_version: serverbee_common::constants::PROTOCOL_VERSION,
                    capabilities: None,
                    capability_event_ack: false,
                },
            )
            .await;
            read_agent_until(&mut ws, |m| matches!(m, AgentMessage::SystemInfo { .. })).await;

            // Start an upload while CAP_FILE is granted.
            let target = files_dir_for_server
                .join("inflight.bin")
                .to_string_lossy()
                .to_string();
            send_server_msg(
                &mut ws,
                &ServerMessage::FileUploadStart {
                    transfer_id: "up-revoke-1".into(),
                    path: target,
                    size: 16,
                },
            )
            .await;
            read_agent_until(&mut ws, |m| {
                matches!(
                    m,
                    AgentMessage::FileUploadAck {
                        transfer_id,
                        offset: 0
                    } if transfer_id == "up-revoke-1"
                )
            })
            .await;

            // Confirm the .sb-part file exists before revocation.
            let part_count_before = std::fs::read_dir(&files_dir_for_server)
                .unwrap()
                .filter_map(Result::ok)
                .filter(|e| e.file_name().to_string_lossy().ends_with(".sb-part"))
                .count();
            assert_eq!(part_count_before, 1);

            // Revoke CAP_FILE via the grant store so CapabilityAuthority emits a transition.
            let revoke_now = chrono::Utc::now().timestamp();
            let mut store = CapabilityGrantStore::load(&grants_path);
            store.remove("file", revoke_now);
            store.flush().unwrap();

            // Reporter must cancel active transfers and emit FileUploadError for up-revoke-1.
            let err_msg = read_agent_until(&mut ws, |m| {
                matches!(
                    m,
                    AgentMessage::FileUploadError { transfer_id, .. } if transfer_id == "up-revoke-1"
                )
            })
            .await;
            assert!(matches!(
                err_msg,
                AgentMessage::FileUploadError { error, .. } if error.contains("revoked")
            ));

            // Temp file must have been deleted by cancel_all_transfers().
            let part_count_after = std::fs::read_dir(&files_dir_for_server)
                .unwrap()
                .filter_map(Result::ok)
                .filter(|e| e.file_name().to_string_lossy().ends_with(".sb-part"))
                .count();
            assert_eq!(
                part_count_after, 0,
                "CAP_FILE revocation must remove active upload .sb-part files"
            );

            // Also verify CapabilitiesChanged reports CAP_FILE cleared.
            let changed = read_agent_until(&mut ws, |m| {
                matches!(
                    m,
                    AgentMessage::CapabilitiesChanged { capabilities, .. }
                        if capabilities & CAP_FILE == 0
                )
            })
            .await;
            assert!(matches!(changed, AgentMessage::CapabilitiesChanged { .. }));

            ws.send(WsMessage::Close(None)).await.ok();
        });

        run_connect_once(&mut reporter, Duration::from_secs(10))
            .await
            .expect("connect finished")
            .expect("clean exit");
        server.await.unwrap();
        authority_loop.abort();
        let _ = authority_loop.await;
    }

    #[tokio::test]
    async fn test_e2e_connect_timeout_fails_on_stalled_handshake() {
        let (listener, addr) = bind_fake_server().await;
        let tmp = tempfile::tempdir().unwrap();
        let cfg = e2e_config(&addr, tmp.path());
        let mut reporter = Reporter::new(cfg, CapabilityAuthority::fixed(ALL_CAPS));
        reporter.ws_timeouts = WsTimeouts {
            connect: Duration::from_millis(120),
            ..WsTimeouts::default()
        };

        // Accept TCP connection and stall without replying to HTTP Upgrade.
        let server = tokio::spawn(async move {
            let (_stream, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(2)).await;
        });

        let outcome = run_connect_once(&mut reporter, Duration::from_secs(3))
            .await
            .expect("connect_and_report must not hang past connect timeout");
        let err = outcome.expect_err("stalled handshake must error");
        assert!(
            err.to_string().contains("connect timed out"),
            "unexpected error: {err}"
        );
        server.abort();
    }

    #[tokio::test]
    async fn test_e2e_welcome_timeout_fails_when_server_stays_silent() {
        let (listener, addr) = bind_fake_server().await;
        let tmp = tempfile::tempdir().unwrap();
        let cfg = e2e_config(&addr, tmp.path());
        let mut reporter = Reporter::new(cfg, CapabilityAuthority::fixed(ALL_CAPS));
        reporter.ws_timeouts = WsTimeouts {
            welcome: Duration::from_millis(150),
            ..WsTimeouts::default()
        };

        let server = tokio::spawn(async move {
            let _ws = accept_ws(&listener).await;
            tokio::time::sleep(Duration::from_secs(2)).await;
        });

        let outcome = run_connect_once(&mut reporter, Duration::from_secs(3))
            .await
            .expect("connect_and_report must not hang past welcome timeout");
        let err = outcome.expect_err("silent welcome must error");
        assert!(
            err.to_string().contains("Welcome"),
            "unexpected error: {err}"
        );
        server.abort();
    }

    #[tokio::test]
    async fn test_e2e_read_watchdog_sends_ping_and_disconnects_on_blackhole() {
        let (listener, addr) = bind_fake_server().await;
        let tmp = tempfile::tempdir().unwrap();
        let cfg = e2e_config(&addr, tmp.path());
        let mut reporter = Reporter::new(cfg, CapabilityAuthority::fixed(ALL_CAPS));
        reporter.ws_timeouts = WsTimeouts {
            ping_interval: Duration::from_millis(80),
            read_timeout: Duration::from_millis(250),
            ..WsTimeouts::default()
        };

        // Server upgrades WS, sends Welcome, then stops reading/responding (blackhole).
        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 30).await;
            // Read SystemInfo then completely freeze the socket without answering pings.
            let _ = handshake_collect_system_info(&mut ws).await;
            tokio::time::sleep(Duration::from_secs(2)).await;
        });

        let outcome = run_connect_once(&mut reporter, Duration::from_secs(3))
            .await
            .expect("watchdog must break out of blackholed connection");
        let err = outcome.expect_err("blackholed connection must return Err");
        assert!(
            err.to_string().contains("read activity timed out"),
            "unexpected error: {err}"
        );
        server.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_e2e_fast_first_report_and_async_probe_with_hanging_tailscale_socket() {
        let (listener, addr) = bind_fake_server().await;
        let tmp = tempfile::tempdir().unwrap();
        let hang_sock = tmp.path().join("hang.sock");
        let hang_listener = tokio::net::UnixListener::bind(&hang_sock).unwrap();

        // Accept and hold open forever without responding (simulating stuck tailscaled).
        let hang_daemon = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = hang_listener.accept().await {
                held.push(stream);
            }
        });

        let mut cfg = e2e_config(&addr, tmp.path());
        cfg.tailscale.socket_path = hang_sock.to_string_lossy().to_string();
        let mut reporter = Reporter::new(cfg, CapabilityAuthority::fixed(ALL_CAPS));

        let t0 = std::time::Instant::now();
        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            // Large report_interval (30s) proves we don't wait a full interval for report #1.
            send_welcome(&mut ws, 30).await;
            let _ = handshake_collect_system_info(&mut ws).await;
            let sysinfo_ms = t0.elapsed().as_millis();
            let _ = read_agent_until(&mut ws, |m| matches!(m, AgentMessage::Report(_))).await;
            let first_report_ms = t0.elapsed().as_millis();
            ws.send(WsMessage::Close(None)).await.ok();
            (sysinfo_ms, first_report_ms)
        });

        run_connect_once(&mut reporter, Duration::from_secs(5))
            .await
            .expect("connect finished")
            .expect("clean exit");
        let (sysinfo_ms, first_report_ms) = server.await.unwrap();
        hang_daemon.abort();

        assert!(
            sysinfo_ms < 1_500,
            "SystemInfo must not stall on hanging tailscaled socket (took {sysinfo_ms}ms)"
        );
        assert!(
            first_report_ms < 2_000,
            "First report must arrive promptly instead of waiting 30s report_interval (took {first_report_ms}ms)"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_e2e_slow_tailscale_socket_promotes_asynchronously_via_features_update() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (listener, addr) = bind_fake_server().await;
        let tmp = tempfile::tempdir().unwrap();
        let slow_sock = tmp.path().join("slow-tailscaled.sock");
        let ts_listener = tokio::net::UnixListener::bind(&slow_sock).unwrap();

        // Delay response past INITIAL_PROBE_GRACE (100ms) so SystemInfo goes
        // out first without stalling, and the still-running probe promotes
        // asynchronously via FeaturesUpdate + TailscaleStatus.
        let ts_daemon = tokio::spawn(async move {
            let (mut stream, _) = ts_listener.accept().await.unwrap();
            let mut req = [0u8; 512];
            let _ = stream.read(&mut req).await.unwrap();
            tokio::time::sleep(Duration::from_millis(250)).await;
            let body = r#"{"Version":"1.78.1","BackendState":"Running","TailscaleIPs":["100.64.9.1"],"Self":{"HostName":"slow-node","DNSName":"slow-node.ts.net.","Online":true}}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(resp.as_bytes()).await.unwrap();
        });

        let mut cfg = e2e_config(&addr, tmp.path());
        cfg.tailscale.socket_path = slow_sock.to_string_lossy().to_string();
        let mut reporter = Reporter::new(cfg, CapabilityAuthority::fixed(ALL_CAPS));

        let server = tokio::spawn(async move {
            let mut ws = accept_ws(&listener).await;
            send_welcome(&mut ws, 30).await;

            // SystemInfo is sent once grace expires (without tailscale yet).
            let sys_info = handshake_collect_system_info(&mut ws).await;
            match sys_info {
                AgentMessage::SystemInfo { info, .. } => {
                    assert!(
                        !info.features.contains(&"tailscale".to_string()),
                        "slow socket exceeding grace should not stall SystemInfo, got {:?}",
                        info.features
                    );
                }
                other => panic!("expected SystemInfo, got {other:?}"),
            }

            // Still-running probe must NOT have been aborted: it promotes via
            // FeaturesUpdate and pushes initial TailscaleStatus shortly after.
            let features_update = read_agent_until(&mut ws, |m| {
                matches!(
                    m,
                    AgentMessage::FeaturesUpdate { features }
                        if features.contains(&"tailscale".to_string())
                )
            })
            .await;
            assert!(matches!(
                features_update,
                AgentMessage::FeaturesUpdate { .. }
            ));

            let ts_status = read_agent_until(&mut ws, |m| {
                matches!(m, AgentMessage::TailscaleStatus { msg_id: None, .. })
            })
            .await;
            if let AgentMessage::TailscaleStatus { status, .. } = ts_status {
                assert_eq!(status.summary.tailscale_ips, vec!["100.64.9.1"]);
            }

            ws.send(WsMessage::Close(None)).await.ok();
        });

        run_connect_once(&mut reporter, Duration::from_secs(5))
            .await
            .expect("connect finished")
            .expect("clean exit");
        server.await.unwrap();
        ts_daemon.await.unwrap();
    }
}
