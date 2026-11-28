//! Capacity grants name the accepted workload within its authenticated boot.

use serde::{Deserialize, Serialize};

pub const MARKER: &str = "/etc/conjet/native-core-admission";
pub const PRESSURE_MARKER: &str = "/etc/conjet/native-core-pressure-fixture";
pub const LOST_EXEC_REPLY_MARKER: &str = "/etc/conjet/native-lost-exec-reply-fixture";
pub const TRACE_MARKER: &str = "/etc/conjet/native-core-latency-trace";
pub const CAPACITY: usize = 8;
pub const PENDING_WATCH_CAPABILITY: &str = "core_pending_watch_v1";
pub const PENDING_WATCH_MS: u64 = 30;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Admission {
    pub workload_id: String,
    pub sequence: u64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    pub owned: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub idle_services: usize,
    pub pending: Vec<Admission>,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}
