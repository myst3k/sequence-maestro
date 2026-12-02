//! The generated state file: written once by `discover` (onboarding), then
//! read back by the engine each cycle. Not hand-edited — re-run `discover` to
//! refresh it. JSON so it's trivially diffable.

use std::io;

use jiff::civil::Date;
use serde::{Deserialize, Serialize};

use crate::allocator::FundingStrategy;
use crate::schedule::PaySchedule;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct State {
    pub discovered_at: Date,
    /// The canonical funding rhythm the allocator counts against.
    pub pay_schedule: PaySchedule,
    /// How to ration the pool on a short month (chosen at onboarding).
    #[serde(default)]
    pub funding_strategy: FundingStrategy,
    /// The pod(s) income flows into — the engine funds bills *from* these.
    /// Detected by tracing where each income source sends its money, ranked by
    /// how often money lands there.
    #[serde(default)]
    pub pools: Vec<PoolRef>,
    /// Where `rebalance` parks reclaimed surplus (the emergency / rainy-day fund).
    /// Detected at onboarding by pod name; override with `--to`.
    #[serde(default)]
    pub reclaim_pod: Option<String>,
    /// Full discovery detail, per income source.
    pub income_sources: Vec<IncomeSource>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PoolRef {
    pub pod_id: String,
    pub name: String,
    /// How many income transfers landed here (confidence / dominance signal).
    pub deposits_seen: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IncomeSource {
    pub name: String,
    pub classification: Classification,
    /// Detected cadence (absent for irregular sources).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schedule: Option<PaySchedule>,
    /// Median of recent deposits; the regular floor and windfall threshold.
    /// `null` for irregular sources — nothing reliable to expect.
    pub typical_amount_cents: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Classification {
    Regular,
    Irregular,
}

/// The state file as read once at the start of a run (the daemon rereads it per
/// cycle). Missing means not onboarded yet; unreadable or malformed is an error,
/// never a silent fallback to the default schedule.
#[derive(Debug, Clone, Default)]
pub struct Onboarding(Option<State>);

impl Onboarding {
    pub fn load(path: &str) -> io::Result<Self> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self(None)),
            Err(e) => return Err(io::Error::new(e.kind(), format!("{path}: {e}"))),
        };
        serde_json::from_str(&text)
            .map(|s| Self(Some(s)))
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{path}: {e}")))
    }

    pub fn state(&self) -> Option<&State> {
        self.0.as_ref()
    }

    /// The funding rhythm to plan against, and whether it came from onboarding
    /// (false: the semi-monthly default).
    pub fn pay_schedule(&self) -> (PaySchedule, bool) {
        match &self.0 {
            Some(s) => (s.pay_schedule.clone(), true),
            None => (PaySchedule::default(), false),
        }
    }

    pub fn funding_strategy(&self) -> FundingStrategy {
        self.0
            .as_ref()
            .map(|s| s.funding_strategy)
            .unwrap_or_default()
    }
}

impl State {
    pub fn save(&self, path: &str) -> io::Result<()> {
        let text = serde_json::to_string_pretty(self)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        std::fs::write(path, text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> String {
        let dir = std::env::temp_dir().join(format!("maestro-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name).to_string_lossy().into_owned()
    }

    #[test]
    fn missing_state_file_means_not_onboarded() {
        let o = Onboarding::load(&temp_path("absent.json")).unwrap();
        assert!(o.state().is_none());
        assert!(!o.pay_schedule().1);
    }

    #[test]
    fn malformed_state_file_is_an_error() {
        let path = temp_path("broken.json");
        std::fs::write(&path, "{ not json").unwrap();
        let err = Onboarding::load(&path).unwrap_err();
        assert!(err.to_string().contains("broken.json"), "{err}");
    }
}
