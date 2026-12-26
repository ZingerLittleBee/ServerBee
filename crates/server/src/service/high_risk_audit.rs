use chrono::{DateTime, Utc};
use serde::Serialize;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct TerminalAuditContext {
    pub server_id: String,
    pub user_id: String,
    pub ip: String,
    pub started_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DockerLogsAuditContext {
    pub server_id: String,
    pub user_id: String,
    pub ip: String,
    pub container_id: String,
    pub tail: Option<u64>,
    pub follow: bool,
    pub started_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ExecAuditContext {
    pub user_id: String,
    pub ip: String,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DockerViewResource {
    Containers,
    Stats,
    Info,
    Events,
    Networks,
    Volumes,
}

impl DockerViewResource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Containers => "containers",
            Self::Stats => "stats",
            Self::Info => "info",
            Self::Events => "events",
            Self::Networks => "networks",
            Self::Volumes => "volumes",
        }
    }
}

#[cfg(test)]
mod tests {
    
    

}
