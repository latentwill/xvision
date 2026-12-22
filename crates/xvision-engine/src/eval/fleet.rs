//! Live fleet manifest (`fleet.toml`) for launching/managing all active
//! forward-test strategies from a single declarative file.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

/// Declarative definition of a live/testnet trading fleet.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FleetManifest {
    #[serde(default)]
    pub defaults: FleetDefaults,
    #[serde(rename = "strategy")]
    pub strategies: Vec<FleetEntry>,
}

/// Shared defaults applied to entries that omit a field.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FleetDefaults {
    pub venue: Option<String>,
    pub network: Option<String>,
    pub capital: Option<f64>,
    pub assets: Option<Vec<String>>,
    pub time_limit_secs: Option<u64>,
}

/// Single strategy deployment in a fleet manifest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FleetEntry {
    pub strategy_id: String,
    pub granularity: String,
    pub warmup_bars: u32,
    #[serde(default)]
    pub venue: Option<String>,
    #[serde(default)]
    pub network: Option<String>,
    #[serde(default)]
    pub capital: Option<f64>,
    #[serde(default)]
    pub assets: Option<Vec<String>>,
    #[serde(default)]
    pub time_limit_secs: Option<u64>,
    #[serde(default)]
    pub tags: Vec<String>,
}

impl FleetManifest {
    /// Parse a TOML fleet manifest and validate required fields.
    pub fn parse_toml(raw: &str) -> Result<Self> {
        let manifest: Self = toml::from_str(raw).context("parse fleet manifest TOML")?;
        manifest.validate()?;
        Ok(manifest)
    }

    pub fn validate(&self) -> Result<()> {
        if self.strategies.is_empty() {
            bail!("fleet manifest must define at least one [[strategy]] entry");
        }
        for (i, entry) in self.strategies.iter().enumerate() {
            if entry.strategy_id.trim().is_empty() {
                bail!("fleet strategy[{i}]: strategy_id must not be empty");
            }
            if entry.granularity.trim().is_empty() {
                bail!("fleet strategy[{i}] ({}): granularity must not be empty", entry.strategy_id);
            }
            if entry.warmup_bars == 0 {
                bail!("fleet strategy[{i}] ({}): warmup_bars must be > 0", entry.strategy_id);
            }
            let cap = entry.capital.or(self.defaults.capital).unwrap_or(0.0);
            if !cap.is_finite() || cap <= 0.0 {
                bail!("fleet strategy[{i}] ({}): capital must be > 0", entry.strategy_id);
            }
            let assets = entry.assets.as_ref().or(self.defaults.assets.as_ref());
            if assets.is_none_or(|a| a.is_empty()) {
                bail!("fleet strategy[{i}] ({}): assets must not be empty", entry.strategy_id);
            }
            let venue = entry.venue.as_deref().or(self.defaults.venue.as_deref()).unwrap_or("");
            if venue.trim().is_empty() {
                bail!("fleet strategy[{i}] ({}): venue must not be empty", entry.strategy_id);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_valid_fleet_manifest() {
        let toml = r#"
[defaults]
venue = "aster"
network = "testnet"
capital = 2500.0
assets = ["BTC/USD", "ETH/USD", "SOL/USD"]
time_limit_secs = 2592000

[[strategy]]
strategy_id = "v3p3_chop_bb_pct_4h_m_c2r_3"
granularity = "4h"
warmup_bars = 350
tags = ["live", "4h-shadow"]

[[strategy]]
strategy_id = "s15v2_bear_ema_atrt_30"
granularity = "15m"
warmup_bars = 5000
tags = ["live", "15m-shadow"]
"#;
        let fleet = FleetManifest::parse_toml(toml).expect("valid fleet");
        assert_eq!(fleet.strategies.len(), 2);
        assert_eq!(fleet.defaults.capital, Some(2500.0));
    }

    #[test]
    fn reject_fleet_missing_capital() {
        let toml = r#"
[defaults]
venue = "aster"
assets = ["BTC/USD"]

[[strategy]]
strategy_id = "s1"
granularity = "4h"
warmup_bars = 100
"#;
        assert!(FleetManifest::parse_toml(toml).is_err());
    }
}
