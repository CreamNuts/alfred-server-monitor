use crate::nvidia::HostGpuSnapshot;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum IpcRequest {
    GetSnapshot {
        #[serde(default)]
        force_refresh: bool,
        #[serde(default)]
        wait_ms: u64,
    },
    Status,
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonMeta {
    pub pid: u32,
    pub uptime_secs: u64,
    pub idle_ttl_secs: u64,
    pub poll_in_flight: bool,
    pub warm_hosts: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IpcResponse {
    Snapshot {
        hosts: Vec<HostGpuSnapshot>,
        daemon: DaemonMeta,
    },
    Status {
        daemon: DaemonMeta,
    },
    Ack {
        message: String,
    },
    Error {
        message: String,
    },
}
