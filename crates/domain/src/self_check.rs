//! Exchange self-check settings and sanitized reports persisted by the control plane.
//! Exchange requests, credentials, and the scheduler remain outside this module.

use crate::{MarketType, Venue};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub enabled: bool,
    pub time_utc: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            time_utc: "04:00".into(),
        }
    }
}

impl Settings {
    #[must_use]
    pub fn hour_minute(&self) -> Option<(u8, u8)> {
        let [h1, h2, b':', m1, m2] = *self.time_utc.as_bytes() else {
            return None;
        };
        let parse = |a: u8, b: u8| {
            (a.is_ascii_digit() && b.is_ascii_digit()).then(|| (a - b'0') * 10 + b - b'0')
        };
        let (hour, minute) = (parse(h1, h2)?, parse(m1, m2)?);
        (hour < 24 && minute < 60).then_some((hour, minute))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    Schedule,
    Manual,
    Rc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pass,
    Fail,
    Skipped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Public,
    Private,
    OrderChain,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub category: Category,
    pub venue: Venue,
    pub market: MarketType,
    pub account: Option<String>,
    pub instrument: Option<String>,
    pub check: String,
    pub status: Status,
    pub error_kind: Option<String>,
    pub field: Option<String>,
    pub message: Option<String>,
    pub duration_ms: u64,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    pub pass: usize,
    pub fail: usize,
    pub skipped: usize,
    #[serde(default)]
    pub instruments_halted: usize,
    #[serde(default)]
    pub specs_rejected: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnomalyCounts {
    pub venue: Venue,
    pub market: MarketType,
    pub dropped: u64,
    pub halted: u64,
    pub degraded: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub id: String,
    pub trigger: Trigger,
    pub started_at: String,
    pub finished_at: String,
    pub version: String,
    pub summary: Summary,
    pub checks: Vec<Check>,
    pub data_anomalies: Vec<AnomalyCounts>,
}

#[derive(Debug, Serialize)]
pub struct View {
    pub settings: Settings,
    pub latest: Option<Run>,
    pub history: Vec<Run>,
    pub running: bool,
}
