use std::collections::{BTreeSet, HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use once_cell::sync::Lazy;
use regex::Regex;
use russh::client::{self, AuthResult, KeyboardInteractiveAuthResponse};
use russh::keys::{PublicKey, PublicKeyOrCertificate};
use russh::{ChannelMsg, Disconnect, MethodKind};
use serde::{Deserialize, Serialize};
use tokio::sync::{RwLock, broadcast, watch};
use url::Url;
use uuid::Uuid;

use crate::error::AppError;
use crate::service::agent_authority::{
    Actor, OfferId, OfferTtl, RequestSource, RevokeOffer, ServerId,
};
use crate::service::server::ServerService;
use crate::service::server_onboarding::{
    OnboardServer, OnboardingError, OnboardingRequestId, OnboardingResult, ServerProfile,
};
use crate::service::server_tag::validate_tags;
use crate::service::tailscale_control::{
    EffectiveTailscaleConfig, LocalPeerStatus, find_matching_server_by_identity, localapi_request,
    probe_local_tailscaled_full, validate_preferred_server_url, validate_ssh_user,
};
use crate::state::AppState;
use serverbee_common::constants::CapabilityKey;
use serverbee_common::tailscale_types::{is_cgnat_ipv4, is_tailscale_ipv6};

pub const DEFAULT_INSTALL_SCRIPT_URL: &str =
    "https://raw.githubusercontent.com/ZingerLittleBee/ServerBee/main/deploy/install.sh";

const MAX_LOG_LINES: usize = 2000;
const MAX_LOG_LINE_BYTES: usize = 4096;
const TERMINAL_JOB_RETENTION_SECS: i64 = 1800;
const MAX_STORED_JOBS: usize = 100;
const SSE_BROADCAST_CAPACITY: usize = 256;
const SUDO_REQUIRED_MARKER: &str = "__SERVERBEE_SUDO_REQUIRED__";
const ONLINE_POLL_INTERVAL_MS: u64 = 500;

static URL_REGEX: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"https?://[^\s"'<>]+"#).expect("valid URL regex"));

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SshDeployStatus {
    Pending,
    Connecting,
    VerifyingHostKey,
    AwaitingCheck,
    Installing,
    WaitingOnline,
    Succeeded,
    Failed,
    Cancelled,
}

impl SshDeployStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Connecting => "connecting",
            Self::VerifyingHostKey => "verifying_host_key",
            Self::AwaitingCheck => "awaiting_check",
            Self::Installing => "installing",
            Self::WaitingOnline => "waiting_online",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SshDeployErrorCode {
    SshDeployDisabled,
    DeviceNotReady,
    HostKeyMismatch,
    AclDenied,
    SudoRequired,
    InstallFailed,
    Timeout,
    Cancelled,
}

impl SshDeployErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SshDeployDisabled => "ssh_deploy_disabled",
            Self::DeviceNotReady => "device_not_ready",
            Self::HostKeyMismatch => "host_key_mismatch",
            Self::AclDenied => "acl_denied",
            Self::SudoRequired => "sudo_required",
            Self::InstallFailed => "install_failed",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
pub struct StartTailscaleSshDeployRequest {
    pub device_id: String,
    #[serde(default)]
    pub ssh_user: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub group_id: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub remark: Option<String>,
    #[serde(default)]
    pub capabilities: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct StartTailscaleSshDeployResponse {
    pub job_id: String,
    pub server_id: Option<String>,
    pub status: String,
    pub target_hostname: String,
    pub target_ip: String,
    pub ssh_user: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct SshDeployLogLine {
    pub seq: u64,
    pub timestamp: String,
    pub stream: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct TailscaleSshDeployJobResponse {
    pub job_id: String,
    pub device_id: String,
    pub target_hostname: String,
    pub target_ip: String,
    pub ssh_user: String,
    pub server_id: Option<String>,
    pub server_name: String,
    pub status: String,
    pub check_url: Option<String>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub exit_code: Option<i32>,
    pub created_at: String,
    pub updated_at: String,
    pub finished_at: Option<String>,
    pub logs: Vec<SshDeployLogLine>,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CancelTailscaleSshDeployResponse {
    pub job_id: String,
    pub status: String,
    pub cancelled: bool,
}

#[derive(Debug, Clone, Deserialize, Default, utoipa::IntoParams)]
pub struct SshDeployStreamQuery {
    #[serde(default)]
    pub since_seq: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SshDeployStatusEvent {
    pub seq: u64,
    pub status: String,
    pub server_id: Option<String>,
    pub check_url: Option<String>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub exit_code: Option<i32>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SshDeployDoneEvent {
    pub seq: u64,
    pub status: String,
    pub server_id: Option<String>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub exit_code: Option<i32>,
    pub finished_at: String,
}

#[derive(Debug, Clone)]
pub struct SshDeploySseFrame {
    pub seq: u64,
    pub event: &'static str,
    pub data: String,
}

pub struct SshDeployStreamSnapshot {
    pub initial_status: SshDeploySseFrame,
    pub replayed_logs: Vec<SshDeploySseFrame>,
    pub terminal_done: Option<SshDeploySseFrame>,
    pub snapshot_seq: u64,
    pub receiver: broadcast::Receiver<SshDeploySseFrame>,
}

struct JobInner {
    job_id: String,
    stable_id: String,
    device_id: String,
    target_hostname: String,
    target_ip: String,
    ssh_user: String,
    server_id: Option<String>,
    offer_id: Option<OfferId>,
    server_name: String,
    status: SshDeployStatus,
    check_url: Option<String>,
    error_code: Option<SshDeployErrorCode>,
    error_message: Option<String>,
    exit_code: Option<i32>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    finished_at: Option<DateTime<Utc>>,
    seq: u64,
    status_seq: u64,
    logs: VecDeque<SshDeployLogLine>,
    secret_code: Option<String>,
}

impl JobInner {
    fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    fn scrub(&self, text: &str) -> String {
        match self.secret_code.as_deref() {
            Some(code) if !code.is_empty() => redact_enrollment_code(text, code),
            _ => text.to_string(),
        }
    }

    fn to_response(&self) -> TailscaleSshDeployJobResponse {
        TailscaleSshDeployJobResponse {
            job_id: self.job_id.clone(),
            device_id: self.device_id.clone(),
            target_hostname: self.target_hostname.clone(),
            target_ip: self.target_ip.clone(),
            ssh_user: self.ssh_user.clone(),
            server_id: self.server_id.clone(),
            server_name: self.server_name.clone(),
            status: self.status.as_str().to_string(),
            check_url: self.check_url.clone(),
            error_code: self.error_code.map(|c| c.as_str().to_string()),
            error_message: self.error_message.clone(),
            exit_code: self.exit_code,
            created_at: self.created_at.to_rfc3339(),
            updated_at: self.updated_at.to_rfc3339(),
            finished_at: self.finished_at.map(|t| t.to_rfc3339()),
            logs: self.logs.iter().cloned().collect(),
        }
    }

    fn build_status_frame(&self, seq: u64) -> SshDeploySseFrame {
        let payload = SshDeployStatusEvent {
            seq,
            status: self.status.as_str().to_string(),
            server_id: self.server_id.clone(),
            check_url: self.check_url.clone(),
            error_code: self.error_code.map(|c| c.as_str().to_string()),
            error_message: self.error_message.clone(),
            exit_code: self.exit_code,
            updated_at: self.updated_at.to_rfc3339(),
        };
        SshDeploySseFrame {
            seq,
            event: "status",
            data: serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string()),
        }
    }

    fn build_done_frame(&self, seq: u64) -> SshDeploySseFrame {
        let finished = self.finished_at.unwrap_or(self.updated_at).to_rfc3339();
        let payload = SshDeployDoneEvent {
            seq,
            status: self.status.as_str().to_string(),
            server_id: self.server_id.clone(),
            error_code: self.error_code.map(|c| c.as_str().to_string()),
            error_message: self.error_message.clone(),
            exit_code: self.exit_code,
            finished_at: finished,
        };
        SshDeploySseFrame {
            seq,
            event: "done",
            data: serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string()),
        }
    }
}

struct JobEntry {
    inner: RwLock<JobInner>,
    events_tx: broadcast::Sender<SshDeploySseFrame>,
    cancel_tx: watch::Sender<bool>,
}

impl JobEntry {
    async fn set_secret(&self, code: String) {
        let mut guard = self.inner.write().await;
        guard.secret_code = Some(code);
    }

    async fn record_onboarded(&self, server_id: String, offer_id: OfferId) {
        let mut guard = self.inner.write().await;
        guard.server_id = Some(server_id);
        guard.offer_id = Some(offer_id);
    }

    async fn get_revocable_offer(&self) -> Option<(String, OfferId)> {
        let guard = self.inner.read().await;
        match (&guard.server_id, &guard.offer_id) {
            (Some(sid), Some(oid)) => Some((sid.clone(), oid.clone())),
            _ => None,
        }
    }

    async fn transition(&self, status: SshDeployStatus, check_url: Option<String>) {
        let frame = {
            let mut guard = self.inner.write().await;
            if guard.status.is_terminal() {
                return;
            }
            guard.status = status;
            if status == SshDeployStatus::AwaitingCheck {
                if check_url.is_some() {
                    guard.check_url = check_url;
                }
            } else {
                guard.check_url = None;
            }
            guard.updated_at = Utc::now();
            let seq = guard.next_seq();
            guard.status_seq = seq;
            guard.build_status_frame(seq)
        };
        let _ = self.events_tx.send(frame);
    }

    async fn push_log(&self, stream: &str, raw_text: &str) {
        let frame = {
            let mut guard = self.inner.write().await;
            let scrubbed = guard.scrub(raw_text);
            let truncated = truncate_utf8_bytes(&scrubbed, MAX_LOG_LINE_BYTES);
            let now = Utc::now();
            let seq = guard.next_seq();
            let line = SshDeployLogLine {
                seq,
                timestamp: now.to_rfc3339(),
                stream: stream.to_string(),
                text: truncated,
            };
            if guard.logs.len() >= MAX_LOG_LINES {
                guard.logs.pop_front();
            }
            guard.logs.push_back(line.clone());
            guard.updated_at = now;
            SshDeploySseFrame {
                seq,
                event: "log",
                data: serde_json::to_string(&line).unwrap_or_else(|_| "{}".to_string()),
            }
        };
        let _ = self.events_tx.send(frame);
    }

    async fn finish_succeeded(&self, exit_code: Option<i32>) {
        let (status_frame, done_frame) = {
            let mut guard = self.inner.write().await;
            if guard.status.is_terminal() {
                return;
            }
            let now = Utc::now();
            guard.status = SshDeployStatus::Succeeded;
            guard.check_url = None;
            guard.error_code = None;
            guard.error_message = None;
            guard.exit_code = exit_code;
            guard.updated_at = now;
            guard.finished_at = Some(now);
            let status_seq = guard.next_seq();
            guard.status_seq = status_seq;
            let status_frame = guard.build_status_frame(status_seq);
            let done_seq = guard.next_seq();
            let done_frame = guard.build_done_frame(done_seq);
            (status_frame, done_frame)
        };
        let _ = self.events_tx.send(status_frame);
        let _ = self.events_tx.send(done_frame);
    }

    async fn finish_failed(
        &self,
        error_code: SshDeployErrorCode,
        error_message: impl Into<String>,
        exit_code: Option<i32>,
    ) {
        let raw_msg = error_message.into();
        let (status_frame, done_frame) = {
            let mut guard = self.inner.write().await;
            if guard.status.is_terminal() {
                return;
            }
            let now = Utc::now();
            let scrubbed = guard.scrub(&raw_msg);
            guard.status = SshDeployStatus::Failed;
            guard.check_url = None;
            guard.error_code = Some(error_code);
            guard.error_message = Some(scrubbed);
            if exit_code.is_some() {
                guard.exit_code = exit_code;
            }
            guard.updated_at = now;
            guard.finished_at = Some(now);
            let status_seq = guard.next_seq();
            guard.status_seq = status_seq;
            let status_frame = guard.build_status_frame(status_seq);
            let done_seq = guard.next_seq();
            let done_frame = guard.build_done_frame(done_seq);
            (status_frame, done_frame)
        };
        let _ = self.events_tx.send(status_frame);
        let _ = self.events_tx.send(done_frame);
    }

    async fn finish_cancelled(&self, reason: &str) -> (SshDeployStatus, bool) {
        let frames = {
            let mut guard = self.inner.write().await;
            if guard.status.is_terminal() {
                return (guard.status, false);
            }
            let now = Utc::now();
            let scrubbed_log = guard.scrub("Deployment cancelled by administrator.");
            let truncated_log = truncate_utf8_bytes(&scrubbed_log, MAX_LOG_LINE_BYTES);
            let log_seq = guard.next_seq();
            let log_line = SshDeployLogLine {
                seq: log_seq,
                timestamp: now.to_rfc3339(),
                stream: "system".to_string(),
                text: truncated_log,
            };
            if guard.logs.len() >= MAX_LOG_LINES {
                guard.logs.pop_front();
            }
            guard.logs.push_back(log_line.clone());
            let log_frame = SshDeploySseFrame {
                seq: log_seq,
                event: "log",
                data: serde_json::to_string(&log_line).unwrap_or_else(|_| "{}".to_string()),
            };

            guard.status = SshDeployStatus::Cancelled;
            guard.check_url = None;
            guard.error_code = Some(SshDeployErrorCode::Cancelled);
            guard.error_message = Some(reason.to_string());
            guard.updated_at = now;
            guard.finished_at = Some(now);
            let status_seq = guard.next_seq();
            guard.status_seq = status_seq;
            let status_frame = guard.build_status_frame(status_seq);
            let done_seq = guard.next_seq();
            let done_frame = guard.build_done_frame(done_seq);
            (log_frame, status_frame, done_frame)
        };
        let _ = self.events_tx.send(frames.0);
        let _ = self.events_tx.send(frames.1);
        let _ = self.events_tx.send(frames.2);
        (SshDeployStatus::Cancelled, true)
    }

    async fn current_status(&self) -> SshDeployStatus {
        self.inner.read().await.status
    }
}

pub struct TailscaleSshDeployService {
    jobs: RwLock<HashMap<String, Arc<JobEntry>>>,
}

impl Default for TailscaleSshDeployService {
    fn default() -> Self {
        Self::new()
    }
}

impl TailscaleSshDeployService {
    pub fn new() -> Self {
        Self {
            jobs: RwLock::new(HashMap::new()),
        }
    }

    pub async fn start_deploy(
        &self,
        state: &Arc<AppState>,
        actor_id: &str,
        req: StartTailscaleSshDeployRequest,
    ) -> Result<StartTailscaleSshDeployResponse, AppError> {
        let effective = state.tailscale_control.effective_config(&state.db).await?;
        if !effective.ssh_deploy_enabled {
            return Err(AppError::Forbidden(format!(
                "{}: Tailscale SSH remote deployment is disabled; enable it in Settings -> Tailscale",
                SshDeployErrorCode::SshDeployDisabled.as_str()
            )));
        }

        let device_id = req.device_id.trim().to_string();
        if device_id.is_empty() {
            return Err(AppError::Validation("device_id is required".to_string()));
        }

        let ssh_user = match req.ssh_user.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(user) => validate_ssh_user(user)?,
            None => validate_ssh_user(&effective.ssh_default_user)?,
        };

        let capabilities = validate_optional_capabilities(req.capabilities.as_deref())?;
        let tags = validate_tags(&req.tags)?;

        let script_url = resolve_install_script_url(&effective.ssh_install_script_url)?;

        let probe = probe_local_tailscaled_full(&effective.socket_path).await;
        let Some(local_status) = probe.status.as_ref() else {
            return Err(AppError::Validation(format!(
                "{}: local tailscaled daemon is unavailable",
                SshDeployErrorCode::DeviceNotReady.as_str()
            )));
        };
        if local_status.backend_state != "Running" {
            return Err(AppError::Validation(format!(
                "{}: local tailscaled backend state is '{}'",
                SshDeployErrorCode::DeviceNotReady.as_str(),
                local_status.backend_state
            )));
        }

        let server_url_raw = state
            .tailscale_control
            .resolve_server_tailnet_url_with_local(&effective, Some(local_status))
            .await
            .filter(|u| !u.trim().is_empty())
            .ok_or_else(|| {
                AppError::Validation(
                    "Server Tailnet URL is not configured and could not be derived from local tailscaled"
                        .to_string(),
                )
            })?;
        let server_url = validate_preferred_server_url(&server_url_raw)?;
        if server_url.is_empty() {
            return Err(AppError::Validation(
                "Server Tailnet URL is required for remote deployment".to_string(),
            ));
        }

        let peer = find_peer_by_device_id(&local_status.peer, &device_id).ok_or_else(|| {
            AppError::Validation(format!(
                "{}: target peer '{}' was not found in local tailscaled status",
                SshDeployErrorCode::DeviceNotReady.as_str(),
                device_id
            ))
        })?;

        if !peer.online {
            return Err(AppError::Validation(format!(
                "{}: target peer '{}' is offline",
                SshDeployErrorCode::DeviceNotReady.as_str(),
                device_id
            )));
        }
        if !is_linux_os(&peer.os) {
            return Err(AppError::Validation(format!(
                "{}: target peer OS '{}' is not supported for remote Linux agent deployment",
                SshDeployErrorCode::DeviceNotReady.as_str(),
                peer.os
            )));
        }
        if peer.ssh_host_keys.is_empty() {
            return Err(AppError::Validation(format!(
                "{}: target peer does not advertise Tailscale SSH host keys",
                SshDeployErrorCode::DeviceNotReady.as_str()
            )));
        }

        let allowed_host_keys: Vec<PublicKey> = peer
            .ssh_host_keys
            .iter()
            .filter_map(|line| PublicKey::from_openssh(line.trim()).ok())
            .collect();
        if allowed_host_keys.is_empty() {
            return Err(AppError::Validation(format!(
                "{}: target peer advertised no parseable SSH host keys",
                SshDeployErrorCode::DeviceNotReady.as_str()
            )));
        }

        let (target_ip_addr, peer_v4, peer_v6) =
            select_peer_tailscale_ip(&peer.tailscale_ips).ok_or_else(|| {
                AppError::Validation(format!(
                    "{}: target peer has no valid Tailscale IP address",
                    SshDeployErrorCode::DeviceNotReady.as_str()
                ))
            })?;
        let target_ip = target_ip_addr.to_string();

        let clean_dns = peer.dns_name.trim().trim_end_matches('.').to_string();
        let target_hostname = if !peer.host_name.trim().is_empty() {
            peer.host_name.trim().to_string()
        } else if !clean_dns.is_empty() {
            clean_dns.split('.').next().unwrap_or(&clean_dns).to_string()
        } else {
            target_ip.clone()
        };

        let server_name = match req.name.as_deref().map(str::trim) {
            Some(n) if !n.is_empty() => {
                if n.len() > 128 || n.chars().any(char::is_control) {
                    return Err(AppError::Validation(
                        "name must be 1-128 non-control characters".to_string(),
                    ));
                }
                n.to_string()
            }
            _ => target_hostname.clone(),
        };

        let servers = ServerService::list_servers(&state.db).await?;
        let matched = find_matching_server_by_identity(
            peer_v4.as_deref(),
            peer_v6.as_deref(),
            (!clean_dns.is_empty()).then_some(clean_dns.as_str()),
            &target_hostname,
            &servers,
        );
        if matched.is_some() {
            return Err(AppError::Validation(format!(
                "{}: target peer '{}' is already linked to an existing server",
                SshDeployErrorCode::DeviceNotReady.as_str(),
                target_hostname
            )));
        }

        if state.config.auth.max_servers > 0
            && servers.len() >= state.config.auth.max_servers as usize
        {
            return Err(AppError::Conflict(format!(
                "Server limit reached ({})",
                state.config.auth.max_servers
            )));
        }

        let stable_id = if !peer.id.trim().is_empty() {
            peer.id.trim().to_string()
        } else if !peer.public_key.trim().is_empty() {
            peer.public_key.trim().to_string()
        } else {
            device_id.clone()
        };

        let job_id = Uuid::new_v4().to_string();
        let now = Utc::now();
        let (events_tx, _) = broadcast::channel(SSE_BROADCAST_CAPACITY);
        let (cancel_tx, cancel_rx) = watch::channel(false);

        let entry = Arc::new(JobEntry {
            inner: RwLock::new(JobInner {
                job_id: job_id.clone(),
                stable_id: stable_id.clone(),
                device_id: device_id.clone(),
                target_hostname: target_hostname.clone(),
                target_ip: target_ip.clone(),
                ssh_user: ssh_user.clone(),
                server_id: None,
                offer_id: None,
                server_name: server_name.clone(),
                status: SshDeployStatus::Pending,
                check_url: None,
                error_code: None,
                error_message: None,
                exit_code: None,
                created_at: now,
                updated_at: now,
                finished_at: None,
                seq: 1,
                status_seq: 1,
                logs: VecDeque::new(),
                secret_code: None,
            }),
            events_tx,
            cancel_tx,
        });

        {
            let mut jobs = self.jobs.write().await;
            prune_jobs_locked(&mut jobs, now).await;

            for existing in jobs.values() {
                let inner = existing.inner.read().await;
                if inner.stable_id == stable_id && !inner.status.is_terminal() {
                    return Err(AppError::Conflict(format!(
                        "An SSH deployment is already running for device '{target_hostname}'"
                    )));
                }
            }

            jobs.insert(job_id.clone(), entry.clone());
        }

        let local_control_url = match probe.socket_path.as_deref() {
            Some(sock) => fetch_local_control_url(sock).await,
            None => None,
        };
        let allowed_check_origins = Arc::new(build_allowed_check_origins(
            &effective,
            local_control_url.as_deref(),
        ));

        let worker_ctx = DeployWorkerContext {
            state: Arc::clone(state),
            job: entry,
            cancel_rx,
            job_id: job_id.clone(),
            actor_id: actor_id.to_string(),
            stable_id,
            target_ip_addr,
            target_ip: target_ip.clone(),
            ssh_user: ssh_user.clone(),
            server_name,
            group_id: req
                .group_id
                .map(|g| g.trim().to_string())
                .filter(|g| !g.is_empty()),
            tags,
            remark: req
                .remark
                .map(|r| r.trim().to_string())
                .filter(|r| !r.is_empty()),
            capabilities,
            server_url,
            script_url,
            allowed_host_keys: Arc::new(allowed_host_keys),
            allowed_check_origins,
            connect_timeout: Duration::from_secs(effective.ssh_connect_timeout_secs),
            deploy_timeout: Duration::from_secs(effective.ssh_deploy_timeout_secs),
        };

        tokio::spawn(async move {
            run_deploy_worker(worker_ctx).await;
        });

        Ok(StartTailscaleSshDeployResponse {
            job_id,
            server_id: None,
            status: SshDeployStatus::Pending.as_str().to_string(),
            target_hostname,
            target_ip,
            ssh_user,
        })
    }

    pub async fn get_job(&self, job_id: &str) -> Result<TailscaleSshDeployJobResponse, AppError> {
        let entry = self.lookup_job(job_id).await?;
        let guard = entry.inner.read().await;
        Ok(guard.to_response())
    }

    pub async fn subscribe_stream(
        &self,
        job_id: &str,
        since_seq: u64,
    ) -> Result<SshDeployStreamSnapshot, AppError> {
        let entry = self.lookup_job(job_id).await?;
        let receiver = entry.events_tx.subscribe();
        let guard = entry.inner.read().await;
        let snapshot_seq = guard.seq;
        let initial_status = guard.build_status_frame(guard.status_seq);
        let replayed_logs = guard
            .logs
            .iter()
            .filter(|line| line.seq > since_seq)
            .map(|line| SshDeploySseFrame {
                seq: line.seq,
                event: "log",
                data: serde_json::to_string(line).unwrap_or_else(|_| "{}".to_string()),
            })
            .collect();
        let terminal_done = guard
            .status
            .is_terminal()
            .then(|| guard.build_done_frame(guard.seq));

        Ok(SshDeployStreamSnapshot {
            initial_status,
            replayed_logs,
            terminal_done,
            snapshot_seq,
            receiver,
        })
    }

    pub async fn cancel_job(
        &self,
        state: &Arc<AppState>,
        actor_id: &str,
        job_id: &str,
    ) -> Result<CancelTailscaleSshDeployResponse, AppError> {
        let entry = self.lookup_job(job_id).await?;
        let _ = entry.cancel_tx.send(true);
        let (final_status, cancelled) = entry
            .finish_cancelled("Deployment cancelled by administrator")
            .await;

        if cancelled
            && let Some((server_id, offer_id)) = entry.get_revocable_offer().await
        {
            revoke_offer_best_effort(state, actor_id, job_id, &server_id, &offer_id).await;
        }

        Ok(CancelTailscaleSshDeployResponse {
            job_id: job_id.to_string(),
            status: final_status.as_str().to_string(),
            cancelled,
        })
    }

    async fn lookup_job(&self, job_id: &str) -> Result<Arc<JobEntry>, AppError> {
        let jobs = self.jobs.read().await;
        jobs.get(job_id)
            .cloned()
            .ok_or_else(|| AppError::NotFound(format!("SSH deploy job '{job_id}' not found")))
    }
}

async fn prune_jobs_locked(jobs: &mut HashMap<String, Arc<JobEntry>>, now: DateTime<Utc>) {
    let cutoff = now - chrono::Duration::seconds(TERMINAL_JOB_RETENTION_SECS);
    let mut terminal_jobs: Vec<(String, DateTime<Utc>, DateTime<Utc>)> = Vec::new();
    for (id, entry) in jobs.iter() {
        let inner = entry.inner.read().await;
        if inner.status.is_terminal() {
            let finished = inner.finished_at.unwrap_or(inner.updated_at);
            terminal_jobs.push((id.clone(), inner.created_at, finished));
        }
    }

    for (id, _, finished) in &terminal_jobs {
        if *finished < cutoff {
            jobs.remove(id);
        }
    }

    if jobs.len() >= MAX_STORED_JOBS {
        terminal_jobs.retain(|(id, _, _)| jobs.contains_key(id));
        terminal_jobs.sort_by_key(|(_, created, _)| *created);
        for (id, _, _) in terminal_jobs {
            if jobs.len() < MAX_STORED_JOBS {
                break;
            }
            jobs.remove(&id);
        }
    }
}

struct DeployWorkerContext {
    state: Arc<AppState>,
    job: Arc<JobEntry>,
    cancel_rx: watch::Receiver<bool>,
    job_id: String,
    actor_id: String,
    stable_id: String,
    target_ip_addr: IpAddr,
    target_ip: String,
    ssh_user: String,
    server_name: String,
    group_id: Option<String>,
    tags: Vec<String>,
    remark: Option<String>,
    capabilities: Option<Vec<String>>,
    server_url: String,
    script_url: String,
    allowed_host_keys: Arc<Vec<PublicKey>>,
    allowed_check_origins: Arc<Vec<AllowedCheckOrigin>>,
    connect_timeout: Duration,
    deploy_timeout: Duration,
}

struct TailscaleSshHandler {
    allowed_host_keys: Arc<Vec<PublicKey>>,
    allowed_check_origins: Arc<Vec<AllowedCheckOrigin>>,
    host_key_verified: Arc<AtomicBool>,
    host_key_mismatch: Arc<AtomicBool>,
    check_url_seen: Arc<StdMutex<Option<String>>>,
    job: Arc<JobEntry>,
}

impl client::Handler for TailscaleSshHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        self.job
            .transition(SshDeployStatus::VerifyingHostKey, None)
            .await;
        self.job
            .push_log(
                "system",
                "Verifying remote SSH host key against LocalAPI Peer.SSH_HostKeys...",
            )
            .await;

        let remote_pk = server_public_key.public_key();
        let matched = self
            .allowed_host_keys
            .iter()
            .any(|allowed| allowed.key_data() == remote_pk.key_data());

        if matched {
            self.host_key_verified.store(true, Ordering::SeqCst);
            self.job
                .push_log(
                    "system",
                    "Remote SSH host key verified against Peer.SSH_HostKeys.",
                )
                .await;
            Ok(true)
        } else {
            self.host_key_mismatch.store(true, Ordering::SeqCst);
            self.job
                .push_log(
                    "system",
                    "SECURITY ALERT: Remote SSH host key does not match Peer.SSH_HostKeys.",
                )
                .await;
            Ok(false)
        }
    }

    async fn auth_banner(
        &mut self,
        banner: &str,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        for line in banner.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                self.job.push_log("system", trimmed).await;
            }
        }
        if let Some(url) = extract_auth_check_url(banner, &self.allowed_check_origins) {
            if let Ok(mut slot) = self.check_url_seen.lock() {
                *slot = Some(url.clone());
            }
            self.job
                .transition(SshDeployStatus::AwaitingCheck, Some(url))
                .await;
        }
        Ok(())
    }
}

enum RaceOutcome<T> {
    Ready(T),
    Cancelled,
    TimedOut,
}

async fn race_with_cancel_and_deadline<F, T>(
    fut: F,
    cancel_rx: &mut watch::Receiver<bool>,
    deadline: tokio::time::Instant,
) -> RaceOutcome<T>
where
    F: std::future::Future<Output = T>,
{
    if *cancel_rx.borrow() {
        return RaceOutcome::Cancelled;
    }
    let sleep = tokio::time::sleep_until(deadline);
    tokio::pin!(sleep);
    tokio::pin!(fut);

    tokio::select! {
        res = &mut fut => RaceOutcome::Ready(res),
        _ = &mut sleep => RaceOutcome::TimedOut,
        _ = cancel_rx.wait_for(|&c| c) => RaceOutcome::Cancelled,
    }
}

async fn run_deploy_worker(mut ctx: DeployWorkerContext) {
    let deploy_deadline = tokio::time::Instant::now() + ctx.deploy_timeout;
    let connect_deadline =
        std::cmp::min(tokio::time::Instant::now() + ctx.connect_timeout, deploy_deadline);

    ctx.job.transition(SshDeployStatus::Connecting, None).await;
    ctx.job
        .push_log(
            "system",
            &format!(
                "Connecting to {}:22 as '{}' via Tailscale SSH...",
                ctx.target_ip, ctx.ssh_user
            ),
        )
        .await;

    let ssh_config = client::Config {
        inactivity_timeout: None,
        keepalive_interval: Some(Duration::from_secs(15)),
        keepalive_max: 3,
        nodelay: true,
        ..Default::default()
    };

    let host_key_verified = Arc::new(AtomicBool::new(false));
    let host_key_mismatch = Arc::new(AtomicBool::new(false));
    let check_url_seen = Arc::new(StdMutex::new(None));

    let handler = TailscaleSshHandler {
        allowed_host_keys: Arc::clone(&ctx.allowed_host_keys),
        allowed_check_origins: Arc::clone(&ctx.allowed_check_origins),
        host_key_verified: Arc::clone(&host_key_verified),
        host_key_mismatch: Arc::clone(&host_key_mismatch),
        check_url_seen: Arc::clone(&check_url_seen),
        job: Arc::clone(&ctx.job),
    };

    let target_sock = SocketAddr::new(ctx.target_ip_addr, 22);
    let mut session = match race_with_cancel_and_deadline(
        client::connect(Arc::new(ssh_config), target_sock, handler),
        &mut ctx.cancel_rx,
        connect_deadline,
    )
    .await
    {
        RaceOutcome::Cancelled => {
            let _ = ctx
                .job
                .finish_cancelled("Deployment cancelled by administrator")
                .await;
            return;
        }
        RaceOutcome::TimedOut => {
            ctx.job
                .push_log("system", "SSH connection timed out.")
                .await;
            ctx.job
                .finish_failed(
                    SshDeployErrorCode::Timeout,
                    format!(
                        "Timed out connecting to {}:22 after {}s",
                        ctx.target_ip,
                        ctx.connect_timeout.as_secs()
                    ),
                    None,
                )
                .await;
            return;
        }
        RaceOutcome::Ready(Ok(handle)) => handle,
        RaceOutcome::Ready(Err(err)) => {
            if host_key_mismatch.load(Ordering::SeqCst)
                || matches!(err, russh::Error::UnknownKey)
            {
                ctx.job
                    .finish_failed(
                        SshDeployErrorCode::HostKeyMismatch,
                        "Remote SSH host key did not match LocalAPI Peer.SSH_HostKeys",
                        None,
                    )
                    .await;
            } else {
                let msg = format!("Failed to establish SSH session: {err}");
                ctx.job.push_log("system", &msg).await;
                ctx.job
                    .finish_failed(SshDeployErrorCode::DeviceNotReady, msg, None)
                    .await;
            }
            return;
        }
    };

    if !host_key_verified.load(Ordering::SeqCst) {
        let _ = session
            .disconnect(Disconnect::HostKeyNotVerifiable, "host key not verified", "")
            .await;
        ctx.job
            .finish_failed(
                SshDeployErrorCode::HostKeyMismatch,
                "Remote SSH host key verification did not complete",
                None,
            )
            .await;
        return;
    }

    match authenticate_tailscale_ssh(
        &mut session,
        &ctx.ssh_user,
        &ctx.job,
        &ctx.allowed_check_origins,
        &mut ctx.cancel_rx,
        deploy_deadline,
    )
    .await
    {
        AuthOutcome::Authenticated => {}
        AuthOutcome::Cancelled => {
            let _ = session
                .disconnect(Disconnect::ByApplication, "cancelled", "")
                .await;
            let _ = ctx
                .job
                .finish_cancelled("Deployment cancelled by administrator")
                .await;
            return;
        }
        AuthOutcome::TimedOut => {
            let _ = session
                .disconnect(Disconnect::ByApplication, "timeout", "")
                .await;
            ctx.job
                .push_log(
                    "system",
                    "Authentication timed out (Check Mode authorization was not completed in time).",
                )
                .await;
            ctx.job
                .finish_failed(
                    SshDeployErrorCode::Timeout,
                    "Timed out during Tailscale SSH authentication",
                    None,
                )
                .await;
            return;
        }
        AuthOutcome::Denied(reason) => {
            let _ = session
                .disconnect(Disconnect::ByApplication, "auth denied", "")
                .await;
            ctx.job.push_log("system", &reason).await;
            ctx.job
                .finish_failed(SshDeployErrorCode::AclDenied, reason, None)
                .await;
            return;
        }
    }

    if ctx.ssh_user != "root" {
        ctx.job
            .push_log(
                "system",
                &format!(
                    "Checking passwordless sudo permission for user '{}'...",
                    ctx.ssh_user
                ),
            )
            .await;
        let sudo_cmd = format!(
            "sudo -n true 2>/dev/null || {{ echo '{SUDO_REQUIRED_MARKER}'; exit 126; }}"
        );
        match exec_ssh_command(
            &session,
            &sudo_cmd,
            &ctx.job,
            &ctx.allowed_check_origins,
            &mut ctx.cancel_rx,
            deploy_deadline,
            false,
        )
        .await
        {
            ExecOutcome::Completed(res) => {
                if res.exit_code != Some(0) || res.saw_sudo_required {
                    let _ = session
                        .disconnect(Disconnect::ByApplication, "sudo required", "")
                        .await;
                    let msg = format!(
                        "User '{}' does not have passwordless sudo (sudo -n) privileges",
                        ctx.ssh_user
                    );
                    ctx.job.push_log("system", &msg).await;
                    ctx.job
                        .finish_failed(SshDeployErrorCode::SudoRequired, msg, res.exit_code)
                        .await;
                    return;
                }
                ctx.job
                    .push_log("system", "Passwordless sudo check passed.")
                    .await;
            }
            ExecOutcome::Cancelled => {
                let _ = session
                    .disconnect(Disconnect::ByApplication, "cancelled", "")
                    .await;
                let _ = ctx
                    .job
                    .finish_cancelled("Deployment cancelled by administrator")
                    .await;
                return;
            }
            ExecOutcome::TimedOut => {
                let _ = session
                    .disconnect(Disconnect::ByApplication, "timeout", "")
                    .await;
                ctx.job
                    .finish_failed(
                        SshDeployErrorCode::Timeout,
                        "Timed out while verifying sudo privileges",
                        None,
                    )
                    .await;
                return;
            }
            ExecOutcome::Failed(err) => {
                let _ = session
                    .disconnect(Disconnect::ByApplication, "probe failed", "")
                    .await;
                let code = if is_acl_error_text(&err) {
                    SshDeployErrorCode::AclDenied
                } else {
                    SshDeployErrorCode::SudoRequired
                };
                ctx.job.push_log("system", &err).await;
                ctx.job.finish_failed(code, err, None).await;
                return;
            }
        }
    }

    if *ctx.cancel_rx.borrow() {
        let _ = session
            .disconnect(Disconnect::ByApplication, "cancelled", "")
            .await;
        let _ = ctx
            .job
            .finish_cancelled("Deployment cancelled by administrator")
            .await;
        return;
    }

    ctx.job
        .push_log(
            "system",
            "Pre-flight checks passed. Creating server record and one-time enrollment offer...",
        )
        .await;

    let (server_id, offer_id, enrollment_code) = match onboard_server_for_ssh_deploy(&ctx).await {
        Ok(tuple) => tuple,
        Err(err) => {
            let _ = session
                .disconnect(Disconnect::ByApplication, "onboarding failed", "")
                .await;
            let msg = format!("Failed to create server onboarding record: {err}");
            ctx.job.push_log("system", &msg).await;
            ctx.job
                .finish_failed(SshDeployErrorCode::InstallFailed, msg, None)
                .await;
            return;
        }
    };

    ctx.job.set_secret(enrollment_code.clone()).await;
    ctx.job
        .record_onboarded(server_id.clone(), offer_id.clone())
        .await;
    ctx.job.transition(SshDeployStatus::Installing, None).await;

    let display_cmd = build_install_command(
        &ctx.ssh_user,
        &ctx.script_url,
        &ctx.server_url,
        "[REDACTED]",
        ctx.capabilities.as_deref(),
    );
    let real_cmd = build_install_command(
        &ctx.ssh_user,
        &ctx.script_url,
        &ctx.server_url,
        &enrollment_code,
        ctx.capabilities.as_deref(),
    );

    ctx.job
        .push_log("system", &format!("Executing remote installer: {display_cmd}"))
        .await;

    let exec_result = exec_ssh_command(
        &session,
        &real_cmd,
        &ctx.job,
        &ctx.allowed_check_origins,
        &mut ctx.cancel_rx,
        deploy_deadline,
        true,
    )
    .await;

    let _ = session
        .disconnect(Disconnect::ByApplication, "done", "")
        .await;

    match exec_result {
        ExecOutcome::Cancelled => {
            revoke_offer_best_effort(&ctx.state, &ctx.actor_id, &ctx.job_id, &server_id, &offer_id)
                .await;
            let _ = ctx
                .job
                .finish_cancelled("Deployment cancelled by administrator")
                .await;
            return;
        }
        ExecOutcome::TimedOut => {
            revoke_offer_best_effort(&ctx.state, &ctx.actor_id, &ctx.job_id, &server_id, &offer_id)
                .await;
            ctx.job
                .push_log("system", "Remote installation timed out.")
                .await;
            ctx.job
                .finish_failed(
                    SshDeployErrorCode::Timeout,
                    format!(
                        "Remote installation timed out after {}s",
                        ctx.deploy_timeout.as_secs()
                    ),
                    None,
                )
                .await;
            return;
        }
        ExecOutcome::Failed(err) => {
            revoke_offer_best_effort(&ctx.state, &ctx.actor_id, &ctx.job_id, &server_id, &offer_id)
                .await;
            let code = if is_acl_error_text(&err) {
                SshDeployErrorCode::AclDenied
            } else {
                SshDeployErrorCode::InstallFailed
            };
            ctx.job.push_log("system", &err).await;
            ctx.job.finish_failed(code, err, None).await;
            return;
        }
        ExecOutcome::Completed(res) => {
            if res.exit_code != Some(0) || res.saw_curl_error_without_stdout {
                revoke_offer_best_effort(
                    &ctx.state,
                    &ctx.actor_id,
                    &ctx.job_id,
                    &server_id,
                    &offer_id,
                )
                .await;
                let code = if res.saw_sudo_required {
                    SshDeployErrorCode::SudoRequired
                } else if res.saw_acl_denied {
                    SshDeployErrorCode::AclDenied
                } else {
                    SshDeployErrorCode::InstallFailed
                };
                let msg = if res.saw_curl_error_without_stdout {
                    "Failed to download install script with curl".to_string()
                } else {
                    match res.exit_code {
                        Some(c) => format!("Remote installer exited with status code {c}"),
                        None => "Remote installer terminated without an exit status".to_string(),
                    }
                };
                ctx.job.push_log("system", &msg).await;
                ctx.job.finish_failed(code, msg, res.exit_code).await;
                return;
            }
        }
    }

    ctx.job
        .transition(SshDeployStatus::WaitingOnline, None)
        .await;
    ctx.job
        .push_log(
            "system",
            "Installer exited cleanly (code 0). Waiting for Agent to connect...",
        )
        .await;

    loop {
        if ctx.state.agent_manager.is_online(&server_id) {
            ctx.state.tailscale_control.invalidate_cache().await;
            ctx.job
                .push_log("system", "Agent connected and online.")
                .await;
            ctx.job.finish_succeeded(Some(0)).await;
            return;
        }

        let next_tick = std::cmp::min(
            tokio::time::Instant::now() + Duration::from_millis(ONLINE_POLL_INTERVAL_MS),
            deploy_deadline,
        );
        match race_with_cancel_and_deadline(
            tokio::time::sleep_until(next_tick),
            &mut ctx.cancel_rx,
            deploy_deadline,
        )
        .await
        {
            RaceOutcome::Cancelled => {
                revoke_offer_best_effort(
                    &ctx.state,
                    &ctx.actor_id,
                    &ctx.job_id,
                    &server_id,
                    &offer_id,
                )
                .await;
                let _ = ctx
                    .job
                    .finish_cancelled("Deployment cancelled by administrator")
                    .await;
                return;
            }
            RaceOutcome::TimedOut => {
                if ctx.state.agent_manager.is_online(&server_id) {
                    ctx.state.tailscale_control.invalidate_cache().await;
                    ctx.job
                        .push_log("system", "Agent connected and online.")
                        .await;
                    ctx.job.finish_succeeded(Some(0)).await;
                    return;
                }
                revoke_offer_best_effort(
                    &ctx.state,
                    &ctx.actor_id,
                    &ctx.job_id,
                    &server_id,
                    &offer_id,
                )
                .await;
                let msg = "Timed out waiting for Agent to come online after installation";
                ctx.job.push_log("system", msg).await;
                ctx.job
                    .finish_failed(SshDeployErrorCode::Timeout, msg, Some(0))
                    .await;
                return;
            }
            RaceOutcome::Ready(()) => {
                if tokio::time::Instant::now() >= deploy_deadline {
                    if ctx.state.agent_manager.is_online(&server_id) {
                        ctx.state.tailscale_control.invalidate_cache().await;
                        ctx.job
                            .push_log("system", "Agent connected and online.")
                            .await;
                        ctx.job.finish_succeeded(Some(0)).await;
                        return;
                    }
                    revoke_offer_best_effort(
                        &ctx.state,
                        &ctx.actor_id,
                        &ctx.job_id,
                        &server_id,
                        &offer_id,
                    )
                    .await;
                    let msg = "Timed out waiting for Agent to come online after installation";
                    ctx.job.push_log("system", msg).await;
                    ctx.job
                        .finish_failed(SshDeployErrorCode::Timeout, msg, Some(0))
                        .await;
                    return;
                }
            }
        }
    }
}

enum AuthOutcome {
    Authenticated,
    Cancelled,
    TimedOut,
    Denied(String),
}

async fn authenticate_tailscale_ssh(
    session: &mut client::Handle<TailscaleSshHandler>,
    ssh_user: &str,
    job: &Arc<JobEntry>,
    allowed_check_origins: &[AllowedCheckOrigin],
    cancel_rx: &mut watch::Receiver<bool>,
    deadline: tokio::time::Instant,
) -> AuthOutcome {
    let none_res =
        race_with_cancel_and_deadline(session.authenticate_none(ssh_user), cancel_rx, deadline)
            .await;

    let remaining = match none_res {
        RaceOutcome::Cancelled => return AuthOutcome::Cancelled,
        RaceOutcome::TimedOut => return AuthOutcome::TimedOut,
        RaceOutcome::Ready(Ok(AuthResult::Success)) => return AuthOutcome::Authenticated,
        RaceOutcome::Ready(Ok(AuthResult::Failure {
            remaining_methods, ..
        })) => remaining_methods,
        RaceOutcome::Ready(Err(err)) => {
            return AuthOutcome::Denied(format!("Tailscale SSH authentication failed: {err}"));
        }
    };

    if !remaining.contains(&MethodKind::KeyboardInteractive) {
        return AuthOutcome::Denied(format!(
            "Tailscale SSH denied access for user '{ssh_user}' (check Tailnet SSH ACL policy)"
        ));
    }

    let mut kb_resp = match race_with_cancel_and_deadline(
        session.authenticate_keyboard_interactive_start(ssh_user, None),
        cancel_rx,
        deadline,
    )
    .await
    {
        RaceOutcome::Cancelled => return AuthOutcome::Cancelled,
        RaceOutcome::TimedOut => return AuthOutcome::TimedOut,
        RaceOutcome::Ready(Ok(resp)) => resp,
        RaceOutcome::Ready(Err(err)) => {
            return AuthOutcome::Denied(format!(
                "Tailscale SSH keyboard-interactive authentication failed: {err}"
            ));
        }
    };

    for _ in 0..8 {
        match kb_resp {
            KeyboardInteractiveAuthResponse::Success => return AuthOutcome::Authenticated,
            KeyboardInteractiveAuthResponse::Failure { .. } => {
                return AuthOutcome::Denied(format!(
                    "Tailscale SSH denied access for user '{ssh_user}' (check Tailnet SSH ACL policy)"
                ));
            }
            KeyboardInteractiveAuthResponse::InfoRequest {
                name,
                instructions,
                prompts,
            } => {
                let mut combined = String::new();
                for part in [name.as_str(), instructions.as_str()]
                    .into_iter()
                    .chain(prompts.iter().map(|p| p.prompt.as_str()))
                {
                    let trimmed = part.trim();
                    if !trimmed.is_empty() {
                        job.push_log("system", trimmed).await;
                        combined.push_str(trimmed);
                        combined.push('\n');
                    }
                }
                if let Some(url) = extract_auth_check_url(&combined, allowed_check_origins) {
                    job.transition(SshDeployStatus::AwaitingCheck, Some(url))
                        .await;
                }
                let answers = vec![String::new(); prompts.len()];
                kb_resp = match race_with_cancel_and_deadline(
                    session.authenticate_keyboard_interactive_respond(answers),
                    cancel_rx,
                    deadline,
                )
                .await
                {
                    RaceOutcome::Cancelled => return AuthOutcome::Cancelled,
                    RaceOutcome::TimedOut => return AuthOutcome::TimedOut,
                    RaceOutcome::Ready(Ok(resp)) => resp,
                    RaceOutcome::Ready(Err(err)) => {
                        return AuthOutcome::Denied(format!(
                            "Tailscale SSH Check Mode authentication failed: {err}"
                        ));
                    }
                };
            }
        }
    }

    AuthOutcome::Denied("Tailscale SSH authentication exceeded maximum interactive rounds".into())
}

struct ExecSummary {
    exit_code: Option<i32>,
    saw_sudo_required: bool,
    saw_acl_denied: bool,
    saw_curl_error_without_stdout: bool,
}

enum ExecOutcome {
    Completed(ExecSummary),
    Cancelled,
    TimedOut,
    Failed(String),
}

async fn exec_ssh_command(
    session: &client::Handle<TailscaleSshHandler>,
    command: &str,
    job: &Arc<JobEntry>,
    allowed_check_origins: &[AllowedCheckOrigin],
    cancel_rx: &mut watch::Receiver<bool>,
    deadline: tokio::time::Instant,
    emit_output_logs: bool,
) -> ExecOutcome {
    let mut channel = match race_with_cancel_and_deadline(
        session.channel_open_session(),
        cancel_rx,
        deadline,
    )
    .await
    {
        RaceOutcome::Cancelled => return ExecOutcome::Cancelled,
        RaceOutcome::TimedOut => return ExecOutcome::TimedOut,
        RaceOutcome::Ready(Ok(ch)) => ch,
        RaceOutcome::Ready(Err(err)) => {
            return ExecOutcome::Failed(format!("Failed to open SSH session channel: {err}"));
        }
    };

    match race_with_cancel_and_deadline(
        channel.exec(true, command.as_bytes()),
        cancel_rx,
        deadline,
    )
    .await
    {
        RaceOutcome::Cancelled => return ExecOutcome::Cancelled,
        RaceOutcome::TimedOut => return ExecOutcome::TimedOut,
        RaceOutcome::Ready(Ok(())) => {}
        RaceOutcome::Ready(Err(err)) => {
            return ExecOutcome::Failed(format!("Failed to execute remote command: {err}"));
        }
    }

    let mut stdout_buf = Vec::new();
    let mut stderr_buf = Vec::new();
    let mut exit_code: Option<i32> = None;
    let mut saw_sudo_required = false;
    let mut saw_acl_denied = false;
    let mut saw_any_stdout = false;
    let mut saw_curl_error = false;
    let mut in_stderr_check_mode = false;

    loop {
        match race_with_cancel_and_deadline(channel.wait(), cancel_rx, deadline).await {
            RaceOutcome::Cancelled => return ExecOutcome::Cancelled,
            RaceOutcome::TimedOut => return ExecOutcome::TimedOut,
            RaceOutcome::Ready(Some(ChannelMsg::Data { data })) => {
                if in_stderr_check_mode {
                    in_stderr_check_mode = false;
                    if emit_output_logs && job.current_status().await == SshDeployStatus::AwaitingCheck {
                        job.transition(SshDeployStatus::Installing, None).await;
                    }
                }
                stdout_buf.extend_from_slice(&data);
                if !data.is_empty() {
                    saw_any_stdout = true;
                }
                for line in drain_lines(&mut stdout_buf) {
                    if is_sudo_required_line(&line) {
                        saw_sudo_required = true;
                    }
                    if is_acl_error_text(&line) {
                        saw_acl_denied = true;
                    }
                    if emit_output_logs {
                        job.push_log("stdout", &line).await;
                    }
                }
            }
            RaceOutcome::Ready(Some(ChannelMsg::ExtendedData { data, .. })) => {
                stderr_buf.extend_from_slice(&data);
                for line in drain_lines(&mut stderr_buf) {
                    if is_sudo_required_line(&line) {
                        saw_sudo_required = true;
                    }
                    if is_acl_error_text(&line) {
                        saw_acl_denied = true;
                    }
                    if line.contains("curl: (") {
                        saw_curl_error = true;
                    }
                    if let Some(url) = extract_stderr_check_url(&line, allowed_check_origins) {
                        in_stderr_check_mode = true;
                        job.transition(SshDeployStatus::AwaitingCheck, Some(url))
                            .await;
                    } else if in_stderr_check_mode
                        && emit_output_logs
                        && !is_tailscale_check_banner_line(&line)
                        && !line.trim().is_empty()
                    {
                        in_stderr_check_mode = false;
                        if job.current_status().await == SshDeployStatus::AwaitingCheck {
                            job.transition(SshDeployStatus::Installing, None).await;
                        }
                    }
                    if emit_output_logs || is_tailscale_check_banner_line(&line) {
                        job.push_log("stderr", &line).await;
                    }
                }
            }
            RaceOutcome::Ready(Some(ChannelMsg::ExitStatus { exit_status })) => {
                exit_code = Some(exit_status as i32);
            }
            RaceOutcome::Ready(Some(ChannelMsg::ExitSignal { signal_name, .. })) => {
                if emit_output_logs {
                    job.push_log(
                        "system",
                        &format!("Remote command terminated by signal {signal_name:?}."),
                    )
                    .await;
                }
            }
            RaceOutcome::Ready(Some(ChannelMsg::Close)) | RaceOutcome::Ready(None) => {
                break;
            }
            RaceOutcome::Ready(Some(_)) => {}
        }
    }

    if let Some(rem) = flush_remaining(&mut stdout_buf) {
        if is_sudo_required_line(&rem) {
            saw_sudo_required = true;
        }
        if is_acl_error_text(&rem) {
            saw_acl_denied = true;
        }
        if emit_output_logs {
            job.push_log("stdout", &rem).await;
        }
    }
    if let Some(rem) = flush_remaining(&mut stderr_buf) {
        if is_sudo_required_line(&rem) {
            saw_sudo_required = true;
        }
        if is_acl_error_text(&rem) {
            saw_acl_denied = true;
        }
        if rem.contains("curl: (") {
            saw_curl_error = true;
        }
        if emit_output_logs || is_tailscale_check_banner_line(&rem) {
            job.push_log("stderr", &rem).await;
        }
    }

    ExecOutcome::Completed(ExecSummary {
        exit_code,
        saw_sudo_required,
        saw_acl_denied,
        saw_curl_error_without_stdout: saw_curl_error && !saw_any_stdout,
    })
}

async fn onboard_server_for_ssh_deploy(
    ctx: &DeployWorkerContext,
) -> Result<(String, OfferId, String), OnboardingError> {
    let request_id = OnboardingRequestId::parse(format!("ts-ssh-deploy-{}", ctx.job_id))
        .map_err(OnboardingError::Invalid)?;
    let source_raw = format!("tailscale:ssh-deploy:{}", ctx.stable_id);
    let source_trimmed = truncate_utf8_bytes(&source_raw, 256);
    let source = RequestSource::parse(source_trimmed).map_err(OnboardingError::Invalid)?;

    let input = OnboardServer {
        actor_id: ctx.actor_id.clone(),
        request_id,
        source,
        profile: ServerProfile {
            renewal: None,
            name: ctx.server_name.clone(),
            group_id: ctx.group_id.clone(),
            tags: ctx.tags.clone(),
            remark: ctx.remark.clone(),
            public_remark: None,
            price: None,
            currency: None,
            billing_cycle: None,
            billing_start_day: None,
            expired_at: None,
            traffic_limit: None,
            traffic_limit_type: None,
        },
        offer_ttl: OfferTtl::default_ttl(),
    };

    match ctx.state.server_onboarding.onboard(input).await? {
        OnboardingResult::Created {
            server_id,
            enrollment,
        } => Ok((
            server_id.into_inner(),
            enrollment.id,
            enrollment.code.expose().to_string(),
        )),
        OnboardingResult::Replayed { .. } => Err(OnboardingError::IdempotencyConflict),
    }
}

async fn revoke_offer_best_effort(
    state: &Arc<AppState>,
    actor_id: &str,
    job_id: &str,
    server_id: &str,
    offer_id: &OfferId,
) {
    let Ok(sid) = ServerId::parse(server_id.to_string()) else {
        return;
    };
    let source_raw = format!("tailscale:ssh-deploy-cleanup:{job_id}");
    let Ok(source) = RequestSource::parse(truncate_utf8_bytes(&source_raw, 256)) else {
        return;
    };
    let res = state
        .agent_authority
        .revoke_offer(RevokeOffer {
            server_id: sid,
            offer_id: offer_id.clone(),
            actor: Actor::User {
                id: actor_id.to_string(),
            },
            source,
        })
        .await;
    if let Err(err) = res {
        tracing::debug!(
            job_id = %job_id,
            server_id = %server_id,
            "Skipping offer revocation after SSH deploy failure/cancel: {err}"
        );
    }
}

pub fn escape_posix_single_quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub fn redact_enrollment_code(text: &str, enrollment_code: &str) -> String {
    if enrollment_code.is_empty() {
        return text.to_string();
    }
    text.replace(enrollment_code, "[REDACTED]")
}

pub fn build_install_command(
    ssh_user: &str,
    script_url: &str,
    server_url: &str,
    enrollment_code: &str,
    capabilities: Option<&[String]>,
) -> String {
    let caps_flag = match capabilities {
        None => String::new(),
        Some([]) => " --caps none".to_string(),
        Some(caps) => format!(" --caps {}", escape_posix_single_quoted(&caps.join(","))),
    };
    let sh_prefix = if ssh_user == "root" {
        "sh"
    } else {
        "sudo -n sh"
    };
    format!(
        "tmp=$(mktemp) && trap 'rm -f \"$tmp\"' EXIT && curl -fsSL {} -o \"$tmp\" && {} \"$tmp\" agent -y --server-url {} --enrollment-code {}{}",
        escape_posix_single_quoted(script_url),
        sh_prefix,
        escape_posix_single_quoted(server_url),
        escape_posix_single_quoted(enrollment_code),
        caps_flag,
    )
}

pub(crate) fn validate_optional_capabilities(
    raw: Option<&[String]>,
) -> Result<Option<Vec<String>>, AppError> {
    let Some(items) = raw else {
        return Ok(None);
    };
    let mut set = BTreeSet::new();
    for item in items {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed: CapabilityKey = trimmed
            .parse()
            .map_err(|e: String| AppError::Validation(e))?;
        set.insert(parsed.as_str());
    }
    Ok(Some(set.into_iter().map(str::to_string).collect()))
}

pub(crate) fn validate_capabilities(raw: Option<&[String]>) -> Result<Vec<String>, AppError> {
    Ok(validate_optional_capabilities(raw)?.unwrap_or_default())
}

pub(crate) fn resolve_install_script_url(configured: &str) -> Result<String, AppError> {
    let trimmed = configured.trim();
    if trimmed.is_empty() {
        return Ok(DEFAULT_INSTALL_SCRIPT_URL.to_string());
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(AppError::Validation(
            "ssh_install_script_url must not contain whitespace or control characters".to_string(),
        ));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|e| AppError::Validation(format!("Invalid ssh_install_script_url: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(AppError::Validation(
            "ssh_install_script_url must use http or https".to_string(),
        ));
    }
    if parsed.host_str().is_none() {
        return Err(AppError::Validation(
            "ssh_install_script_url must contain a host".to_string(),
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(AppError::Validation(
            "ssh_install_script_url must not contain embedded credentials".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

fn find_peer_by_device_id<'a>(
    peers: &'a HashMap<String, LocalPeerStatus>,
    device_id: &str,
) -> Option<&'a LocalPeerStatus> {
    let target = device_id.trim();
    let target_dns = target.trim_end_matches('.');
    peers.values().find(|peer| {
        (!peer.id.trim().is_empty() && peer.id.trim() == target)
            || (!peer.public_key.trim().is_empty() && peer.public_key.trim() == target)
            || (!peer.dns_name.trim().is_empty()
                && peer
                    .dns_name
                    .trim()
                    .trim_end_matches('.')
                    .eq_ignore_ascii_case(target_dns))
            || (!peer.host_name.trim().is_empty()
                && peer.host_name.trim().eq_ignore_ascii_case(target))
    })
}

fn is_linux_os(raw_os: &str) -> bool {
    let lower = raw_os.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    if lower.contains("mac")
        || lower.contains("darwin")
        || lower.contains("win")
        || lower.contains("ios")
        || lower.contains("android")
    {
        return false;
    }
    matches!(
        lower.as_str(),
        "linux"
            | "ubuntu"
            | "debian"
            | "alpine"
            | "centos"
            | "fedora"
            | "rhel"
            | "rocky"
            | "almalinux"
            | "arch"
            | "opensuse"
            | "suse"
            | "nixos"
            | "kali"
            | "raspbian"
            | "oracle"
            | "gentoo"
    ) || lower.contains("linux")
}

fn select_peer_tailscale_ip(ips: &[String]) -> Option<(IpAddr, Option<String>, Option<String>)> {
    let mut v4: Option<Ipv4Addr> = None;
    let mut v6: Option<Ipv6Addr> = None;
    for raw in ips {
        let clean = raw.trim().split('/').next().unwrap_or("");
        if let Ok(ip) = clean.parse::<IpAddr>() {
            match ip {
                IpAddr::V4(addr) if is_cgnat_ipv4(addr) && v4.is_none() => v4 = Some(addr),
                IpAddr::V6(addr) if is_tailscale_ipv6(addr) && v6.is_none() => v6 = Some(addr),
                _ => {}
            }
        }
    }
    let chosen = v4.map(IpAddr::V4).or_else(|| v6.map(IpAddr::V6))?;
    Some((
        chosen,
        v4.map(|a| a.to_string()),
        v6.map(|a| a.to_string()),
    ))
}

fn clean_matched_url(raw: &str) -> String {
    raw.trim_end_matches(['.', ',', ')', ']', ';', '!', ':'])
        .to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowedCheckOrigin {
    pub scheme: String,
    pub host: String,
    pub port: u16,
}

impl AllowedCheckOrigin {
    pub fn from_url(url: &Url) -> Option<Self> {
        let scheme = url.scheme().to_ascii_lowercase();
        if scheme != "http" && scheme != "https" {
            return None;
        }
        let host = url
            .host_str()?
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_ascii_lowercase();
        if host.is_empty() {
            return None;
        }
        let port = url.port_or_known_default()?;
        Some(Self { scheme, host, port })
    }

    pub fn from_raw(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let parsed = Url::parse(trimmed).ok()?;
        Self::from_url(&parsed)
    }
}

async fn fetch_local_control_url(socket_path: &str) -> Option<String> {
    let (code, body) = localapi_request(
        socket_path,
        "GET",
        "/localapi/v0/prefs",
        None,
        Duration::from_secs(2),
    )
    .await?;
    if !(200..300).contains(&code) {
        return None;
    }
    let parsed: serde_json::Value = serde_json::from_str(&body).ok()?;
    let raw = parsed.get("ControlURL")?.as_str()?.trim();
    (!raw.is_empty()).then(|| raw.to_string())
}

fn build_allowed_check_origins(
    effective: &EffectiveTailscaleConfig,
    local_control_url: Option<&str>,
) -> Vec<AllowedCheckOrigin> {
    let mut origins = vec![AllowedCheckOrigin {
        scheme: "https".to_string(),
        host: "login.tailscale.com".to_string(),
        port: 443,
    }];
    if effective.provider == "headscale"
        && let Some(origin) = AllowedCheckOrigin::from_raw(&effective.api_base_url)
        && !origins.contains(&origin)
    {
        origins.push(origin);
    }
    if let Some(raw) = local_control_url
        && let Some(origin) = AllowedCheckOrigin::from_raw(raw)
        && !origins.contains(&origin)
    {
        origins.push(origin);
    }
    origins
}

pub fn is_allowed_check_url(raw: &str, allowed_origins: &[AllowedCheckOrigin]) -> bool {
    let Ok(parsed) = Url::parse(raw) else {
        return false;
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    let Some(origin) = AllowedCheckOrigin::from_url(&parsed) else {
        return false;
    };
    allowed_origins.iter().any(|allowed| allowed == &origin)
}

pub fn extract_auth_check_url(
    text: &str,
    allowed_origins: &[AllowedCheckOrigin],
) -> Option<String> {
    let urls: Vec<String> = URL_REGEX
        .find_iter(text)
        .map(|m| clean_matched_url(m.as_str()))
        .filter(|u| !u.is_empty() && is_allowed_check_url(u, allowed_origins))
        .collect();
    if urls.is_empty() {
        return None;
    }
    if let Some(preferred) = urls.iter().find(|u| u.contains("/a/")) {
        return Some(preferred.clone());
    }
    urls.into_iter().next()
}

pub fn extract_stderr_check_url(
    text: &str,
    allowed_origins: &[AllowedCheckOrigin],
) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let has_context = lower.contains("tailscale ssh")
        || lower.contains("additional check")
        || lower.contains("to authenticate, visit")
        || lower.contains("authenticate, visit:")
        || lower.contains("check mode");
    let urls: Vec<String> = URL_REGEX
        .find_iter(text)
        .map(|m| clean_matched_url(m.as_str()))
        .filter(|u| !u.is_empty() && is_allowed_check_url(u, allowed_origins))
        .collect();
    if urls.is_empty() {
        return None;
    }
    if let Some(preferred) = urls
        .iter()
        .find(|u| u.contains("/a/") && !u.contains("github.com"))
    {
        return Some(preferred.clone());
    }
    if has_context {
        return urls.into_iter().next();
    }
    None
}

fn is_tailscale_check_banner_line(line: &str) -> bool {
    let trimmed = line.trim();
    let lower = trimmed.to_ascii_lowercase();
    trimmed.starts_with('#')
        && (lower.contains("tailscale")
            || lower.contains("authenticate")
            || lower.contains("check")
            || lower.contains("http://")
            || lower.contains("https://"))
}

fn is_sudo_required_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    line.contains(SUDO_REQUIRED_MARKER)
        || lower.contains("a password is required")
        || lower.contains("terminal is required")
        || lower.contains("no tty present")
}

fn is_acl_error_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("permission denied")
        || lower.contains("not allowed")
        || lower.contains("tailscale ssh") && lower.contains("denied")
        || lower.contains("access denied")
        || lower.contains("policy does not allow")
}

fn drain_lines(buf: &mut Vec<u8>) -> Vec<String> {
    let mut out = Vec::new();
    while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
        let mut line_bytes: Vec<u8> = buf.drain(..=pos).collect();
        if line_bytes.last() == Some(&b'\n') {
            line_bytes.pop();
        }
        if line_bytes.last() == Some(&b'\r') {
            line_bytes.pop();
        }
        out.push(String::from_utf8_lossy(&line_bytes).into_owned());
    }
    if buf.len() > MAX_LOG_LINE_BYTES * 2 {
        let chunk: Vec<u8> = buf.drain(..MAX_LOG_LINE_BYTES).collect();
        out.push(String::from_utf8_lossy(&chunk).into_owned());
    }
    out
}

fn flush_remaining(buf: &mut Vec<u8>) -> Option<String> {
    if buf.is_empty() {
        return None;
    }
    let mut bytes = std::mem::take(buf);
    while matches!(bytes.last(), Some(b'\n' | b'\r')) {
        bytes.pop();
    }
    if bytes.is_empty() {
        return None;
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_optional_capabilities_distinguishes_none_from_empty() {
        assert_eq!(validate_optional_capabilities(None).unwrap(), None);

        let empty: Vec<String> = Vec::new();
        assert_eq!(
            validate_optional_capabilities(Some(&empty)).unwrap(),
            Some(Vec::new())
        );

        let caps = vec!["terminal".to_string(), "file".to_string()];
        assert_eq!(
            validate_optional_capabilities(Some(&caps)).unwrap(),
            Some(vec!["file".to_string(), "terminal".to_string()])
        );
    }

    #[test]
    fn build_install_command_omits_caps_for_none_and_emits_none_for_empty() {
        let cmd_default = build_install_command(
            "root",
            "https://example.com/install.sh",
            "https://server.ts.net",
            "enroll-123",
            None,
        );
        assert!(
            !cmd_default.contains("--caps"),
            "None should omit --caps so installer uses defaults: {cmd_default}"
        );

        let empty: Vec<String> = Vec::new();
        let cmd_none = build_install_command(
            "root",
            "https://example.com/install.sh",
            "https://server.ts.net",
            "enroll-123",
            Some(&empty),
        );
        assert!(
            cmd_none.ends_with(" --caps none"),
            "Some([]) must emit ` --caps none`: {cmd_none}"
        );

        let selected = vec!["file".to_string(), "terminal".to_string()];
        let cmd_selected = build_install_command(
            "ubuntu",
            "https://example.com/install.sh",
            "https://server.ts.net",
            "enroll-123",
            Some(&selected),
        );
        assert!(
            cmd_selected.ends_with(" --caps 'file,terminal'"),
            "Some(caps) must emit quoted --caps list: {cmd_selected}"
        );
    }

    #[test]
    fn start_deploy_request_preserves_explicit_empty_capabilities() {
        let omitted: StartTailscaleSshDeployRequest =
            serde_json::from_str(r#"{"device_id":"dev-1"}"#).unwrap();
        assert_eq!(omitted.capabilities, None);

        let explicit_empty: StartTailscaleSshDeployRequest =
            serde_json::from_str(r#"{"device_id":"dev-1","capabilities":[]}"#).unwrap();
        assert_eq!(explicit_empty.capabilities, Some(Vec::new()));
    }
}
