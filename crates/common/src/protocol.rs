use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::constants::CapabilityDeniedReason;
use crate::docker_types::*;
use crate::types::{
    FileEntry, NetworkInterface, NetworkProbeResultData, NetworkProbeTarget, PingResult,
    PingTaskConfig, SystemInfo, SystemReport, TaskResult, TracerouteHop,
};

/// A capability that is temporarily enabled on the agent host until `expires_at`.
/// Reported by the agent for UI countdown; the agent host is the only authority.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TemporaryGrant {
    pub cap: String,
    pub granted_at: i64,
    pub expires_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityChangeAction {
    Granted,
    Expired,
    Revoked,
}

/// A single transition emitted by the agent's grant supervisor, used by the
/// server for audit + alerting. `expires_at`/`granted_by`/`reason` are present
/// only for `granted`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CapabilityChangeEvent {
    pub cap: String,
    pub action: CapabilityChangeAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub granted_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Strict input protocol enum used on `ServerMessage::Traceroute.protocol`
/// and on the server's POST request DTO. Only the three values the user can
/// pick are accepted; legacy is NOT part of this enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum TraceProtocol {
    Icmp,
    Udp,
    Tcp,
}

/// Persisted/read protocol enum. Extends `TraceProtocol` with `Legacy` for
/// records normalized from pre-trippy agents whose actual probe mode is
/// unknown (Unix `traceroute` defaults to UDP, `mtr` is ICMP, Windows
/// `tracert` is ICMP — the legacy agent does not report which ran).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum RecordedProtocol {
    Icmp,
    Udp,
    Tcp,
    Legacy,
}

impl From<TraceProtocol> for RecordedProtocol {
    fn from(p: TraceProtocol) -> Self {
        match p {
            TraceProtocol::Icmp => Self::Icmp,
            TraceProtocol::Udp => Self::Udp,
            TraceProtocol::Tcp => Self::Tcp,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub enum UpgradeStage {
    Downloading,
    Verifying,
    PreFlight,
    Installing,
    Restarting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub enum UpgradeStatus {
    Running,
    Succeeded,
    Failed,
    Timeout,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct UpgradeJobDto {
    pub server_id: String,
    pub job_id: String,
    pub target_version: String,
    pub stage: UpgradeStage,
    pub status: UpgradeStatus,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub backup_path: Option<String>,
    pub started_at: DateTime<Utc>,
    #[serde(default)]
    pub finished_at: Option<DateTime<Utc>>,
}

// --- IP Quality DTOs ---

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub enum UnlockStatus {
    Unlocked,
    Restricted,
    Blocked,
    Failed,
    Unsupported,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct UnlockRequest {
    pub url: String,
    pub method: String,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    pub timeout_ms: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub enum UnlockMatch {
    StatusEquals { code: u16 },
    StatusInRange { min: u16, max: u16 },
    BodyRegex { pattern: String },
    RedirectMatches { pattern: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct UnlockRule {
    #[serde(rename = "match")]
    pub match_: UnlockMatch,
    pub result: UnlockStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct UnlockServiceDef {
    pub id: String,
    pub key: String,
    pub detector: Option<String>,
    pub request: Option<UnlockRequest>,
    pub rules: Option<Vec<UnlockRule>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct UnlockResultData {
    pub service_id: String,
    pub status: UnlockStatus,
    pub region: Option<String>,
    pub latency_ms: Option<u32>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct IpQualitySnapshotData {
    pub ip: String,
    pub asn: Option<String>,
    pub as_org: Option<String>,
    pub country: Option<String>,
    pub region: Option<String>,
    pub city: Option<String>,
    pub ip_type: String,
    pub is_proxy: bool,
    pub is_vpn: bool,
    pub is_hosting: bool,
    pub risk_score: Option<i32>,
    pub risk_level: String,
    #[serde(default)]
    pub is_tor: bool,
    #[serde(default)]
    pub is_abuser: bool,
    #[serde(default)]
    pub is_mobile: bool,
    #[serde(default)]
    pub asn_abuser_score: Option<i32>,
    #[serde(default)]
    pub abuse_email: Option<String>,
    pub checked_at: DateTime<Utc>,
}

/// Agent -> Server messages
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentMessage {
    SystemInfo {
        msg_id: String,
        #[serde(flatten)]
        info: SystemInfo,
        #[serde(default)]
        agent_local_capabilities: Option<u32>,
        #[serde(default)]
        temporary: Vec<TemporaryGrant>,
    },
    CapabilitiesChanged {
        msg_id: String,
        /// Original source transition time; absent on older Agents.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        occurred_at: Option<DateTime<Utc>>,
        capabilities: u32,
        #[serde(default)]
        temporary: Vec<TemporaryGrant>,
        #[serde(default)]
        changes: Vec<CapabilityChangeEvent>,
    },
    Report(SystemReport),
    PingResult(PingResult),
    SecurityEvent(crate::security::SecurityEventPayload),
    TaskResult {
        msg_id: String,
        #[serde(flatten)]
        result: TaskResult,
    },
    TerminalOutput {
        session_id: String,
        data: String, // base64 encoded
    },
    TerminalStarted {
        session_id: String,
    },
    TerminalError {
        session_id: String,
        error: String,
    },
    CapabilityDenied {
        msg_id: Option<String>,
        session_id: Option<String>,
        capability: String,
        reason: CapabilityDeniedReason,
    },
    NetworkProbeResults {
        results: Vec<NetworkProbeResultData>,
    },
    UnlockResults {
        egress_ip: String,
        results: Vec<UnlockResultData>,
        checked_at: DateTime<Utc>,
    },
    // File management responses
    FileListResult {
        msg_id: String,
        path: String,
        entries: Vec<FileEntry>,
        error: Option<String>,
    },
    FileStatResult {
        msg_id: String,
        entry: Option<FileEntry>,
        error: Option<String>,
    },
    FileReadResult {
        msg_id: String,
        content: Option<String>,
        error: Option<String>,
    },
    FileOpResult {
        msg_id: String,
        success: bool,
        error: Option<String>,
    },
    FileDownloadReady {
        transfer_id: String,
        size: u64,
    },
    FileDownloadChunk {
        transfer_id: String,
        offset: u64,
        data: String,
    },
    FileDownloadEnd {
        transfer_id: String,
    },
    FileDownloadError {
        transfer_id: String,
        error: String,
    },
    FileUploadAck {
        transfer_id: String,
        offset: u64,
    },
    FileUploadComplete {
        transfer_id: String,
    },
    FileUploadError {
        transfer_id: String,
        error: String,
    },
    // Docker responses
    DockerInfo {
        msg_id: Option<String>,
        info: DockerSystemInfo,
    },
    DockerContainers {
        msg_id: Option<String>,
        containers: Vec<DockerContainer>,
    },
    DockerStats {
        stats: Vec<DockerContainerStats>,
    },
    DockerLog {
        session_id: String,
        entries: Vec<DockerLogEntry>,
    },
    DockerEvent {
        event: DockerEventInfo,
    },
    FeaturesUpdate {
        features: Vec<String>,
    },
    DockerUnavailable {
        #[serde(skip_serializing_if = "Option::is_none")]
        msg_id: Option<String>,
    },
    DockerNetworks {
        msg_id: String,
        networks: Vec<DockerNetwork>,
    },
    DockerVolumes {
        msg_id: String,
        volumes: Vec<DockerVolume>,
    },
    DockerActionResult {
        msg_id: String,
        success: bool,
        error: Option<String>,
    },
    // Tailscale responses
    TailscaleStatus {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        msg_id: Option<String>,
        status: crate::tailscale_types::TailscaleStatusReport,
    },
    TailscaleUnavailable {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        msg_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    IpChanged {
        ipv4: Option<String>,
        ipv6: Option<String>,
        interfaces: Vec<NetworkInterface>,
    },
    TracerouteResult {
        request_id: String,
        target: String,
        hops: Vec<TracerouteHop>,
        completed: bool,
        error: Option<String>,
    },
    /// Streamed by new (trippy-core) agents. One message per probe round.
    /// `hops` is the FULL accumulated state after this round, not a delta.
    /// `completed=true` marks the final update for `request_id`.
    TracerouteRoundUpdate {
        request_id: String,
        target: String,
        round: u32,
        total_rounds: u32,
        hops: Vec<TracerouteHop>,
        completed: bool,
        error: Option<String>,
    },
    UpgradeProgress {
        msg_id: String,
        #[serde(default)]
        job_id: Option<String>,
        target_version: String,
        stage: UpgradeStage,
    },
    UpgradeResult {
        msg_id: String,
        #[serde(default)]
        job_id: Option<String>,
        target_version: String,
        stage: UpgradeStage,
        error: String,
        #[serde(default)]
        backup_path: Option<String>,
    },
    BlocklistAck {
        results: Vec<crate::firewall::BlocklistAckItem>,
    },
    BlocklistResetAck {
        ok: bool,
        reason: Option<String>,
    },
    Pong,
}

/// Server -> Agent messages
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    Welcome {
        /// Durable capability-event admission and Ack are supported.
        #[serde(default)]
        capability_event_ack: bool,
        server_id: String,
        protocol_version: u32,
        report_interval: u32,
        #[serde(default)]
        capabilities: Option<u32>,
    },
    Ack {
        msg_id: String,
    },
    PingTasksSync {
        tasks: Vec<PingTaskConfig>,
    },
    Exec {
        task_id: String,
        command: String,
        timeout: Option<u32>,
    },
    TerminalOpen {
        session_id: String,
        rows: u16,
        cols: u16,
    },
    TerminalInput {
        session_id: String,
        data: String, // base64 encoded
    },
    TerminalResize {
        session_id: String,
        rows: u16,
        cols: u16,
    },
    TerminalClose {
        session_id: String,
    },
    NetworkProbeSync {
        targets: Vec<NetworkProbeTarget>,
        interval: u32,
        packet_count: u32,
    },
    IpQualitySync {
        services: Vec<UnlockServiceDef>,
        interval_hours: u32,
    },
    IpQualityRunNow,
    // File management commands
    FileList {
        msg_id: String,
        path: String,
    },
    FileDelete {
        msg_id: String,
        path: String,
        recursive: bool,
    },
    FileMkdir {
        msg_id: String,
        path: String,
    },
    FileMove {
        msg_id: String,
        from: String,
        to: String,
    },
    FileStat {
        msg_id: String,
        path: String,
    },
    FileRead {
        msg_id: String,
        path: String,
        max_size: u64,
    },
    FileWrite {
        msg_id: String,
        path: String,
        content: String,
    },
    FileDownloadStart {
        transfer_id: String,
        path: String,
    },
    FileDownloadCancel {
        transfer_id: String,
    },
    FileUploadStart {
        transfer_id: String,
        path: String,
        size: u64,
    },
    FileUploadChunk {
        transfer_id: String,
        offset: u64,
        data: String,
    },
    FileUploadEnd {
        transfer_id: String,
    },
    // Docker commands
    DockerListContainers {
        msg_id: String,
    },
    DockerStartStats {
        interval_secs: u32,
    },
    DockerStopStats,
    DockerContainerAction {
        msg_id: String,
        container_id: String,
        action: DockerAction,
    },
    DockerLogsStart {
        session_id: String,
        container_id: String,
        tail: Option<u64>,
        follow: bool,
    },
    DockerLogsStop {
        session_id: String,
    },
    DockerEventsStart,
    DockerEventsStop,
    DockerGetInfo {
        msg_id: String,
    },
    DockerListNetworks {
        msg_id: String,
    },
    DockerListVolumes {
        msg_id: String,
    },
    // Tailscale commands
    TailscaleGetStatus {
        msg_id: String,
    },
    Traceroute {
        request_id: String,
        target: String,
        max_hops: u8,
        /// Strict enum; defaults to ICMP behavior when missing for old-agent
        /// compatibility.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        protocol: Option<TraceProtocol>,
    },
    Ping,
    /// Agent 自升级。`download_url`/`sha256` 自 pinned-source 版本起**废弃**:
    /// 新 Agent 忽略,仅 `version` 有效(来源由 Agent 本地配置决定)。
    Upgrade {
        version: String,
        #[serde(default)]
        download_url: String,
        #[serde(default)]
        sha256: String,
        #[serde(default)]
        job_id: Option<String>,
    },
    /// Full-state sync. Agent reconciles its nft set diff against this list
    /// and emits one BlocklistAck item per entry it touched.
    BlocklistSync {
        entries: Vec<crate::firewall::BlockEntry>,
    },
    /// Incremental add. Agent applies, then emits a single-item BlocklistAck.
    BlocklistAdd {
        entry: crate::firewall::BlockEntry,
    },
    /// Incremental remove. Agent applies, then emits a single-item BlocklistAck.
    BlocklistRemove {
        id: String,
    },
    /// Unconditional wipe of the agent's firewall state. Honored regardless
    /// of capability bit; intended for capability-revoke cleanup.
    BlocklistReset,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecurityEventBroadcast {
    pub server_id: String,
    pub event_id: String,
    pub event: crate::security::SecurityEventPayload,
}

/// Server -> Browser messages
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BrowserMessage {
    FullSync {
        servers: Vec<crate::types::ServerStatus>,
        #[serde(default)]
        upgrades: Vec<UpgradeJobDto>,
    },
    Update {
        servers: Vec<crate::types::LiveMetrics>,
    },
    /// Authenticated REST catalog invalidation; private billing stays off metric frames.
    ServerCatalogChanged {
        server_ids: Vec<String>,
    },
    ServerOnline {
        server_id: String,
    },
    ServerOffline {
        server_id: String,
    },
    AgentAuthorityChanged {
        server_id: String,
        agent_authority: crate::types::AgentAuthorityStateSummary,
    },
    TailscaleDiscoveryChanged {
        pending_count: usize,
    },
    CapabilitiesChanged {
        server_id: String,
        capabilities: u32,
        agent_local_capabilities: Option<u32>,
        effective_capabilities: Option<u32>,
        #[serde(default)]
        temporary: Vec<TemporaryGrant>,
    },
    SecurityEvent(SecurityEventBroadcast),
    AgentInfoUpdated {
        server_id: String,
        protocol_version: u32,
        #[serde(default)]
        agent_version: Option<String>,
    },
    UpgradeProgress {
        server_id: String,
        job_id: String,
        target_version: String,
        stage: UpgradeStage,
    },
    UpgradeResult {
        server_id: String,
        job_id: String,
        target_version: String,
        status: UpgradeStatus,
        stage: Option<UpgradeStage>,
        error: Option<String>,
        backup_path: Option<String>,
    },
    NetworkProbeUpdate {
        server_id: String,
        results: Vec<NetworkProbeResultData>,
    },
    TracerouteUpdate {
        server_id: String,
        request_id: String,
        target: String,
        /// From the server-side TracerouteRequestMeta cache so any browser
        /// (not only the originator) and reconnecting clients render the
        /// correct label without an extra GET round-trip.
        protocol: RecordedProtocol,
        started_at: i64,
        round: u32,
        total_rounds: u32,
        /// Server-side enriched (hostname filled in; ASN deferred).
        hops: Vec<TracerouteHop>,
        completed: bool,
        error: Option<String>,
    },
    // Docker broadcasts
    DockerUpdate {
        server_id: String,
        containers: Vec<DockerContainer>,
        stats: Option<Vec<DockerContainerStats>>,
    },
    DockerEvent {
        server_id: String,
        event: DockerEventInfo,
    },
    DockerAvailabilityChanged {
        server_id: String,
        available: bool,
    },
    ServerIpChanged {
        server_id: String,
        old_ipv4: Option<String>,
        new_ipv4: Option<String>,
        old_ipv6: Option<String>,
        new_ipv6: Option<String>,
        old_remote_addr: Option<String>,
        new_remote_addr: Option<String>,
    },
    BlocklistChanged {
        kind: crate::firewall::BlocklistChangeKind,
        block_id: String,
        target: String,
    },
    FirewallApplyStateChanged {
        block_id: String,
        server_id: String,
        state: crate::firewall::BlocklistEntryState,
        reason: Option<String>,
    },
    IpQualityUpdate {
        server_id: String,
        unlock_results: Vec<UnlockResultData>,
        ip_quality: Option<IpQualitySnapshotData>,
    },
}

/// Browser -> Server messages (upstream via browser WS)
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BrowserClientMessage {
    DockerSubscribe { server_id: String },
    DockerUnsubscribe { server_id: String },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::DiskIo;

    #[test]
    fn test_welcome_without_capabilities_deserializes() {
        let json =
            r#"{"type":"welcome","server_id":"s1","protocol_version":1,"report_interval":3}"#;
        let msg: ServerMessage = serde_json::from_str(json).unwrap();
        match msg {
            ServerMessage::Welcome { capabilities, .. } => {
                assert_eq!(capabilities, None);
            }
            _ => panic!("Expected Welcome"),
        }
    }

    #[test]
    fn test_welcome_with_capabilities_deserializes() {
        let json = r#"{"type":"welcome","server_id":"s1","protocol_version":2,"report_interval":3,"capabilities":56}"#;
        let msg: ServerMessage = serde_json::from_str(json).unwrap();
        match msg {
            ServerMessage::Welcome { capabilities, .. } => {
                assert_eq!(capabilities, Some(56));
            }
            _ => panic!("Expected Welcome"),
        }
    }

    #[test]
    fn test_capability_denied_round_trip() {
        let msg = AgentMessage::CapabilityDenied {
            msg_id: Some("task-1".to_string()),
            session_id: None,
            capability: "exec".to_string(),
            reason: CapabilityDeniedReason::AgentCapabilityDisabled,
        };
        let json = serde_json::to_string(&msg).unwrap();
        let parsed: AgentMessage = serde_json::from_str(&json).unwrap();
        match parsed {
            AgentMessage::CapabilityDenied {
                msg_id,
                session_id,
                capability,
                reason,
            } => {
                assert_eq!(msg_id, Some("task-1".to_string()));
                assert_eq!(session_id, None);
                assert_eq!(capability, "exec");
                assert_eq!(reason, CapabilityDeniedReason::AgentCapabilityDisabled);
            }
            _ => panic!("Expected CapabilityDenied"),
        }
    }

    #[test]
    fn test_system_info_without_protocol_version() {
        let json = r#"{"type":"system_info","msg_id":"m1","cpu_name":"Intel","cpu_cores":4,"cpu_arch":"x86_64","os":"Linux","kernel_version":"5.4","mem_total":8000000000,"swap_total":0,"disk_total":100000000000,"agent_version":"0.1.0"}"#;
        let msg: AgentMessage = serde_json::from_str(json).unwrap();
        match msg {
            AgentMessage::SystemInfo {
                info,
                agent_local_capabilities,
                ..
            } => {
                assert_eq!(info.protocol_version, 1);
                assert_eq!(agent_local_capabilities, None);
            }
            _ => panic!("Expected SystemInfo"),
        }
    }

    #[test]
    fn test_system_info_round_trip_with_agent_local_capabilities() {
        let msg = AgentMessage::SystemInfo {
            msg_id: "m1".to_string(),
            info: SystemInfo {
                cpu_name: "Intel".to_string(),
                cpu_cores: 4,
                cpu_arch: "x86_64".to_string(),
                os: "Linux".to_string(),
                kernel_version: "6.8".to_string(),
                mem_total: 8_000_000_000,
                swap_total: 0,
                disk_total: 100_000_000_000,
                ipv4: Some("192.0.2.10".to_string()),
                ipv6: None,
                virtualization: Some("kvm".to_string()),
                agent_version: "0.1.0".to_string(),
                protocol_version: 3,
                features: vec!["docker".to_string()],
            },
            agent_local_capabilities: Some(64),
            temporary: vec![],
        };
        let json = serde_json::to_string(&msg).unwrap();
        let parsed: AgentMessage = serde_json::from_str(&json).unwrap();
        match parsed {
            AgentMessage::SystemInfo {
                agent_local_capabilities,
                ..
            } => {
                assert_eq!(agent_local_capabilities, Some(64));
            }
            _ => panic!("Expected SystemInfo"),
        }
    }

    #[test]
    fn test_browser_capabilities_changed_round_trip_with_effective_caps() {
        let msg = BrowserMessage::CapabilitiesChanged {
            server_id: "server-1".to_string(),
            capabilities: 7,
            agent_local_capabilities: Some(64),
            effective_capabilities: Some(0),
            temporary: vec![],
        };
        let json = serde_json::to_string(&msg).unwrap();
        let parsed: BrowserMessage = serde_json::from_str(&json).unwrap();
        match parsed {
            BrowserMessage::CapabilitiesChanged {
                server_id,
                capabilities,
                agent_local_capabilities,
                effective_capabilities,
                ..
            } => {
                assert_eq!(server_id, "server-1");
                assert_eq!(capabilities, 7);
                assert_eq!(agent_local_capabilities, Some(64));
                assert_eq!(effective_capabilities, Some(0));
            }
            _ => panic!("Expected CapabilitiesChanged"),
        }
    }

    #[test]
    fn test_report_with_disk_io_round_trip() {
        let msg = AgentMessage::Report(SystemReport {
            disk_io: Some(vec![DiskIo {
                name: "sda".to_string(),
                read_bytes_per_sec: 1024,
                write_bytes_per_sec: 2048,
            }]),
            ..Default::default()
        });

        let json = serde_json::to_string(&msg).unwrap();
        let parsed: AgentMessage = serde_json::from_str(&json).unwrap();

        match parsed {
            AgentMessage::Report(report) => {
                assert_eq!(report.disk_io.unwrap()[0].name, "sda");
            }
            _ => panic!("Wrong variant"),
        }
    }

    #[test]
    fn test_network_probe_result_with_null_latency() {
        use crate::types::NetworkProbeResultData;
        use chrono::Utc;
        let data = NetworkProbeResultData {
            target_id: "t1".into(),
            avg_latency: None,
            min_latency: None,
            max_latency: None,
            packet_loss: 1.0,
            packet_sent: 10,
            packet_received: 0,
            timestamp: Utc::now(),
        };
        let json = serde_json::to_string(&data).unwrap();
        assert!(json.contains("null"));
        let parsed: NetworkProbeResultData = serde_json::from_str(&json).unwrap();
        assert!(parsed.avg_latency.is_none());
        assert_eq!(parsed.packet_loss, 1.0);
    }

    #[test]
    fn test_traceroute_result_with_error_round_trip() {
        let msg = AgentMessage::TracerouteResult {
            request_id: "req-2".to_string(),
            target: "example.com".to_string(),
            hops: vec![],
            completed: true,
            error: Some("traceroute not installed".to_string()),
        };
        let json = serde_json::to_string(&msg).unwrap();
        let parsed: AgentMessage = serde_json::from_str(&json).unwrap();
        match parsed {
            AgentMessage::TracerouteResult {
                hops,
                completed,
                error,
                ..
            } => {
                assert!(hops.is_empty());
                assert!(completed);
                assert_eq!(error, Some("traceroute not installed".to_string()));
            }
            _ => panic!("Expected TracerouteResult"),
        }
    }

    #[test]
    fn test_server_upgrade_with_job_id_round_trip() {
        let msg = ServerMessage::Upgrade {
            version: "2.0.0".to_string(),
            download_url: "https://example.com/serverbee.tar.gz".to_string(),
            sha256: "abc123".to_string(),
            job_id: Some("job-1".to_string()),
        };

        let json = serde_json::to_string(&msg).unwrap();
        let parsed: ServerMessage = serde_json::from_str(&json).unwrap();

        match parsed {
            ServerMessage::Upgrade {
                version,
                download_url,
                sha256,
                job_id,
            } => {
                assert_eq!(version, "2.0.0");
                assert_eq!(download_url, "https://example.com/serverbee.tar.gz");
                assert_eq!(sha256, "abc123");
                assert_eq!(job_id, Some("job-1".to_string()));
            }
            _ => panic!("Expected Upgrade"),
        }
    }

    #[test]
    fn test_upgrade_messages_without_job_id_stay_backward_compatible() {
        let server_json = r#"{"type":"upgrade","version":"2.0.0","download_url":"https://example.com/serverbee.tar.gz","sha256":"abc123"}"#;
        let server_msg: ServerMessage = serde_json::from_str(server_json).unwrap();
        match server_msg {
            ServerMessage::Upgrade {
                job_id,
                version,
                download_url,
                sha256,
            } => {
                assert_eq!(job_id, None);
                assert_eq!(version, "2.0.0");
                assert_eq!(download_url, "https://example.com/serverbee.tar.gz");
                assert_eq!(sha256, "abc123");
            }
            _ => panic!("Expected Upgrade"),
        }

        let agent_json = r#"{"type":"upgrade_progress","msg_id":"m1","target_version":"2.0.0","stage":"downloading"}"#;
        let agent_msg: AgentMessage = serde_json::from_str(agent_json).unwrap();
        match agent_msg {
            AgentMessage::UpgradeProgress {
                msg_id,
                job_id,
                target_version,
                stage,
            } => {
                assert_eq!(msg_id, "m1");
                assert_eq!(job_id, None);
                assert_eq!(target_version, "2.0.0");
                assert_eq!(stage, UpgradeStage::Downloading);
            }
            _ => panic!("Expected UpgradeProgress"),
        }
    }

    #[test]
    fn test_browser_full_sync_with_upgrades_round_trip() {
        let msg = BrowserMessage::FullSync {
            servers: vec![],
            upgrades: vec![UpgradeJobDto {
                server_id: "server-1".to_string(),
                job_id: "job-1".to_string(),
                target_version: "2.0.0".to_string(),
                stage: UpgradeStage::Installing,
                status: UpgradeStatus::Running,
                error: None,
                backup_path: Some("/backups/server-1.tar.gz".to_string()),
                started_at: chrono::Utc::now(),
                finished_at: None,
            }],
        };

        let json = serde_json::to_string(&msg).unwrap();
        let parsed: BrowserMessage = serde_json::from_str(&json).unwrap();

        match parsed {
            BrowserMessage::FullSync { servers, upgrades } => {
                assert!(servers.is_empty());
                assert_eq!(upgrades.len(), 1);
                assert_eq!(upgrades[0].server_id, "server-1");
                assert_eq!(upgrades[0].job_id, "job-1");
                assert_eq!(upgrades[0].target_version, "2.0.0");
                assert_eq!(upgrades[0].stage, UpgradeStage::Installing);
                assert_eq!(upgrades[0].status, UpgradeStatus::Running);
                assert_eq!(upgrades[0].error, None);
                assert_eq!(
                    upgrades[0].backup_path,
                    Some("/backups/server-1.tar.gz".to_string())
                );
                assert!(upgrades[0].finished_at.is_none());
            }
            _ => panic!("Expected FullSync"),
        }
    }

    #[test]
    fn test_agent_info_updated_accepts_optional_agent_version() {
        let json = r#"{"type":"agent_info_updated","server_id":"server-1","protocol_version":3,"agent_version":"1.2.3"}"#;

        match serde_json::from_str::<BrowserMessage>(json).unwrap() {
            BrowserMessage::AgentInfoUpdated {
                server_id,
                protocol_version,
                agent_version,
            } => {
                assert_eq!(server_id, "server-1");
                assert_eq!(protocol_version, 3);
                assert_eq!(agent_version.as_deref(), Some("1.2.3"));
            }
            _ => panic!("Expected AgentInfoUpdated"),
        }
    }

    #[test]
    fn server_message_blocklist_reset_encodes() {
        let json = serde_json::to_string(&ServerMessage::BlocklistReset).unwrap();
        // Internal-tagged enum with snake_case: {"type":"blocklist_reset"}
        assert_eq!(json, r#"{"type":"blocklist_reset"}"#);
        let parsed: ServerMessage = serde_json::from_str(&json).unwrap();
        assert!(matches!(parsed, ServerMessage::BlocklistReset));
    }

    #[test]
    fn server_message_blocklist_sync_round_trip() {
        use crate::firewall::BlockEntry;
        let msg = ServerMessage::BlocklistSync {
            entries: vec![BlockEntry {
                id: "b1".into(),
                target: "1.2.3.4/32".into(),
                family: 4,
            }],
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"type\":\"blocklist_sync\""));
        assert!(json.contains("\"target\":\"1.2.3.4/32\""));
        let parsed: ServerMessage = serde_json::from_str(&json).unwrap();
        match parsed {
            ServerMessage::BlocklistSync { entries } => {
                assert_eq!(entries.len(), 1);
                assert_eq!(entries[0].id, "b1");
            }
            _ => panic!("Expected BlocklistSync"),
        }
    }

    #[test]
    fn agent_message_blocklist_ack_encodes() {
        use crate::firewall::{BlocklistAckItem, BlocklistEntryState};
        let msg = AgentMessage::BlocklistAck {
            results: vec![BlocklistAckItem {
                id: "b1".into(),
                state: BlocklistEntryState::Present,
                reason: None,
            }],
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"type\":\"blocklist_ack\""));
        assert!(json.contains("\"state\":\"present\""));
        let _: AgentMessage = serde_json::from_str(&json).unwrap();
    }

    #[test]
    fn browser_message_blocklist_changed_encodes() {
        use crate::firewall::BlocklistChangeKind;
        let msg = BrowserMessage::BlocklistChanged {
            kind: BlocklistChangeKind::Created,
            block_id: "b1".into(),
            target: "1.2.3.4/32".into(),
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"type\":\"blocklist_changed\""));
        assert!(json.contains("\"kind\":\"created\""));
        let _: BrowserMessage = serde_json::from_str(&json).unwrap();
    }

    #[test]
    fn test_upgrade_deserializes_without_deprecated_fields() {
        let json = r#"{"type":"upgrade","version":"1.0.0"}"#;
        let msg: ServerMessage = serde_json::from_str(json).unwrap();
        match msg {
            ServerMessage::Upgrade {
                version,
                download_url,
                sha256,
                job_id,
            } => {
                assert_eq!(version, "1.0.0");
                assert_eq!(download_url, "");
                assert_eq!(sha256, "");
                assert_eq!(job_id, None);
            }
            _ => panic!("expected Upgrade"),
        }
    }

    #[test]
    fn test_traceroute_server_message_with_protocol_round_trip() {
        let msg = ServerMessage::Traceroute {
            request_id: "rid-1".into(),
            target: "1.1.1.1".into(),
            max_hops: 30,
            protocol: Some(TraceProtocol::Udp),
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"protocol\":\"udp\""));
        let parsed: ServerMessage = serde_json::from_str(&json).unwrap();
        match parsed {
            ServerMessage::Traceroute { protocol, .. } => {
                assert_eq!(protocol, Some(TraceProtocol::Udp))
            }
            _ => panic!("Expected Traceroute"),
        }
    }

    #[test]
    fn test_traceroute_server_message_protocol_omitted_when_none() {
        // Old agents will see absent key and default to ICMP via existing behavior.
        let msg = ServerMessage::Traceroute {
            request_id: "rid-2".into(),
            target: "8.8.8.8".into(),
            max_hops: 30,
            protocol: None,
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(!json.contains("\"protocol\""), "got: {json}");
    }

    #[test]
    fn test_traceroute_hop_legacy_fields_skipped_when_none() {
        // A new-schema hop (filled by trippy) should NOT carry stale rtt1/2/3
        // keys in its JSON. Round-trip a hop with new fields populated but
        // legacy fields None and assert the serialized form has no rtt* / ip
        // keys (they are skip_serializing_if Option::is_none).
        let hop = TracerouteHop {
            hop: 1,
            ip: None,
            hostname: Some("router.local".into()),
            rtt1: None,
            rtt2: None,
            rtt3: None,
            asn: None,
            ips: vec!["10.0.0.1".into()],
            total_sent: Some(5),
            total_recv: Some(5),
            loss_pct: Some(0.0),
            best_ms: Some(1.1),
            worst_ms: Some(1.5),
            avg_ms: Some(1.3),
            stddev_ms: Some(0.15),
            jitter_ms: Some(0.05),
        };
        let json = serde_json::to_string(&hop).unwrap();
        assert!(!json.contains("\"rtt1\""), "got: {json}");
        assert!(!json.contains("\"ip\":"), "got: {json}");
        assert!(json.contains("\"ips\":[\"10.0.0.1\"]"));
        assert!(json.contains("\"loss_pct\":0.0"));
    }

    #[test]
    fn test_traceroute_hop_new_schema_fields_skipped_when_default() {
        // A legacy-schema hop emitted by an old agent should NOT carry empty
        // ips: [] or null new-schema fields in JSON. Round-trip a legacy hop
        // and assert ips / total_sent etc. are absent.
        let hop = TracerouteHop {
            hop: 2,
            ip: Some("8.8.8.8".into()),
            hostname: Some("dns.google".into()),
            rtt1: Some(12.0),
            rtt2: Some(11.8),
            rtt3: Some(12.3),
            asn: Some("AS15169".into()),
            ips: vec![],
            total_sent: None,
            total_recv: None,
            loss_pct: None,
            best_ms: None,
            worst_ms: None,
            avg_ms: None,
            stddev_ms: None,
            jitter_ms: None,
        };
        let json = serde_json::to_string(&hop).unwrap();
        assert!(!json.contains("\"ips\":"), "got: {json}");
        assert!(!json.contains("\"total_sent\""), "got: {json}");
        assert!(!json.contains("\"loss_pct\""), "got: {json}");
        assert!(json.contains("\"rtt1\":12.0"));
    }

    #[test]
    fn test_trace_protocol_serializes_lowercase() {
        assert_eq!(
            serde_json::to_string(&TraceProtocol::Icmp).unwrap(),
            "\"icmp\""
        );
        assert_eq!(
            serde_json::to_string(&TraceProtocol::Udp).unwrap(),
            "\"udp\""
        );
        assert_eq!(
            serde_json::to_string(&TraceProtocol::Tcp).unwrap(),
            "\"tcp\""
        );
    }

    #[test]
    fn test_trace_protocol_rejects_unknown_value() {
        let err = serde_json::from_str::<TraceProtocol>("\"banana\"").unwrap_err();
        assert!(err.to_string().contains("unknown variant"));
    }

    #[test]
    fn test_trace_protocol_rejects_legacy_value() {
        // Legacy is a DB/read sentinel, not a probe-mode value the agent accepts.
        assert!(serde_json::from_str::<TraceProtocol>("\"legacy\"").is_err());
    }

    #[test]
    fn test_recorded_protocol_serializes_lowercase_including_legacy() {
        assert_eq!(
            serde_json::to_string(&RecordedProtocol::Icmp).unwrap(),
            "\"icmp\""
        );
        assert_eq!(
            serde_json::to_string(&RecordedProtocol::Legacy).unwrap(),
            "\"legacy\""
        );
    }

    #[test]
    fn test_recorded_protocol_from_trace_protocol() {
        assert_eq!(
            RecordedProtocol::from(TraceProtocol::Icmp),
            RecordedProtocol::Icmp
        );
        assert_eq!(
            RecordedProtocol::from(TraceProtocol::Udp),
            RecordedProtocol::Udp
        );
        assert_eq!(
            RecordedProtocol::from(TraceProtocol::Tcp),
            RecordedProtocol::Tcp
        );
    }
}

#[cfg(test)]
mod capability_grant_protocol_tests {
    use super::*;

    #[test]
    fn capabilities_changed_round_trips_with_snake_case_tag() {
        let msg = AgentMessage::CapabilitiesChanged {
            occurred_at: None,
            msg_id: "m1".into(),
            capabilities: 1 | 1852,
            temporary: vec![TemporaryGrant {
                cap: "terminal".into(),
                granted_at: 10,
                expires_at: 1810,
            }],
            changes: vec![CapabilityChangeEvent {
                cap: "terminal".into(),
                action: CapabilityChangeAction::Granted,
                expires_at: Some(1810),
                granted_by: Some("root".into()),
                reason: Some("debug".into()),
            }],
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"type\":\"capabilities_changed\""));
        assert!(json.contains("\"action\":\"granted\""));
        let back: AgentMessage = serde_json::from_str(&json).unwrap();
        match back {
            AgentMessage::CapabilitiesChanged {
                capabilities,
                temporary,
                changes,
                ..
            } => {
                assert_eq!(capabilities, 1 | 1852);
                assert_eq!(temporary.len(), 1);
                assert_eq!(changes[0].action, CapabilityChangeAction::Granted);
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn system_info_temporary_defaults_to_empty_when_absent() {
        let json = r#"{"type":"system_info","msg_id":"x","cpu_name":"c","cpu_cores":1,"cpu_arch":"a","os":"o","kernel_version":"k","mem_total":1,"swap_total":0,"disk_total":1,"ipv4":null,"ipv6":null,"virtualization":null,"agent_version":"1","protocol_version":5,"features":[]}"#;
        let msg: AgentMessage = serde_json::from_str(json).unwrap();
        match msg {
            AgentMessage::SystemInfo { temporary, .. } => assert!(temporary.is_empty()),
            _ => panic!("wrong variant"),
        }
    }
}

#[cfg(test)]
mod capability_admission_compatibility_tests {
    use super::*;
    #[test]
    fn older_welcome_and_capability_events_decode_without_admission_extensions() {
        let old_welcome =
            r#"{"type":"welcome","server_id":"server-a","protocol_version":6,"report_interval":3}"#;
        assert!(matches!(
            serde_json::from_str::<ServerMessage>(old_welcome).unwrap(),
            ServerMessage::Welcome {
                capability_event_ack: false,
                ..
            }
        ));
        let old_event = r#"{"type":"capabilities_changed","msg_id":"original-id","capabilities":1,"changes":[]}"#;
        assert!(matches!(
            serde_json::from_str::<AgentMessage>(old_event).unwrap(),
            AgentMessage::CapabilitiesChanged {
                occurred_at: None,
                ..
            }
        ));
    }
}
