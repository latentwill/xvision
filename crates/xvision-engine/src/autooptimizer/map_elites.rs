//! Multi-regime MAP-Elites archive over `(trade_frequency × regime_profile)`.
//!
//! Replaces single-winner selection so distinct behavioral niches (e.g., a
//! low-frequency defensive variant and a high-frequency trend-capture variant)
//! coexist without overwriting each other.

use std::collections::HashMap;

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use rand::seq::SliceRandom;
use rand::SeedableRng;
use rand_chacha::ChaCha20Rng;
use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};

use super::content_hash::ContentHash;
use super::pool_eval::PoolEvaluation;

pub const TRADE_FREQ_LOW_MAX: f64 = 4.0;
pub const TRADE_FREQ_MEDIUM_MAX: f64 = 15.0;
pub const MAP_ELITES_CELL_COUNT: usize = 12;
const FITNESS_EPS: f64 = 1e-9;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TradeFrequencyBucket {
    Low,
    Medium,
    High,
}

impl TradeFrequencyBucket {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    pub fn from_str(s: &str) -> Result<Self> {
        match s {
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            _ => bail!("unknown TradeFrequencyBucket: {s}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegimeProfileBucket {
    AllWeather,
    TrendCapture,
    Defensive,
    Opportunistic,
}

impl RegimeProfileBucket {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::AllWeather => "all_weather",
            Self::TrendCapture => "trend_capture",
            Self::Defensive => "defensive",
            Self::Opportunistic => "opportunistic",
        }
    }

    pub fn from_str(s: &str) -> Result<Self> {
        match s {
            "all_weather" => Ok(Self::AllWeather),
            "trend_capture" => Ok(Self::TrendCapture),
            "defensive" => Ok(Self::Defensive),
            "opportunistic" => Ok(Self::Opportunistic),
            _ => bail!("unknown RegimeProfileBucket: {s}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct MapElitesCell {
    pub trade_frequency: TradeFrequencyBucket,
    pub regime_profile: RegimeProfileBucket,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ArchiveElite {
    pub bundle_hash: ContentHash,
    pub root_bundle_hash: Option<ContentHash>,
    pub cell: MapElitesCell,
    pub fitness: f64,
    pub trimmed_mean_net_return_pct: f64,
    pub sortino: f64,
    pub calmar: f64,
    pub profitable_fraction: f64,
    pub mean_trades_per_window: f64,
    pub window_count: usize,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum InsertOutcome {
    InsertedNewCell,
    ReplacedElite {
        previous_hash: ContentHash,
        previous_fitness: f64,
    },
    RejectedByElite {
        incumbent_hash: ContentHash,
        incumbent_fitness: f64,
    },
}

/// Bucket a candidate's average window trade count into `Low` / `Medium` / `High`.
pub fn classify_trade_frequency(mean_trades_per_window: f64) -> TradeFrequencyBucket {
    if !mean_trades_per_window.is_finite() || mean_trades_per_window < TRADE_FREQ_LOW_MAX {
        TradeFrequencyBucket::Low
    } else if mean_trades_per_window < TRADE_FREQ_MEDIUM_MAX {
        TradeFrequencyBucket::Medium
    } else {
        TradeFrequencyBucket::High
    }
}

/// Classify a candidate's cross-regime return shape into one of four behavioral niches.
pub fn classify_regime_profile(eval: &PoolEvaluation) -> RegimeProfileBucket {
    let mut bull_returns = Vec::new();
    let mut non_bull_returns = Vec::new();

    for outcome in &eval.outcomes {
        let Some(label) = outcome.regime_label.as_deref() else {
            continue;
        };
        let lower = label.to_ascii_lowercase();
        if lower.contains("bull") || lower.contains("trend") {
            bull_returns.push(outcome.net_return_pct);
        } else if lower.contains("bear")
            || lower.contains("shock")
            || lower.contains("crash")
            || lower.contains("chop")
            || lower.contains("sideways")
            || lower.contains("range")
        {
            non_bull_returns.push(outcome.net_return_pct);
        }
    }

    if !bull_returns.is_empty() && !non_bull_returns.is_empty() {
        let bull_mean = bull_returns.iter().sum::<f64>() / bull_returns.len() as f64;
        let non_bull_mean = non_bull_returns.iter().sum::<f64>() / non_bull_returns.len() as f64;
        if (bull_mean > 0.0 && non_bull_mean > 0.0)
            || (eval.profitable_fraction >= 0.60 && eval.worst_max_drawdown_pct < 15.0)
        {
            return RegimeProfileBucket::AllWeather;
        }
        if bull_mean > non_bull_mean && bull_mean > 0.0 {
            return RegimeProfileBucket::TrendCapture;
        }
        if non_bull_mean >= bull_mean && eval.worst_max_drawdown_pct < 8.0 {
            return RegimeProfileBucket::Defensive;
        }
        return RegimeProfileBucket::Opportunistic;
    }

    if eval.profitable_fraction >= 0.60 && eval.calmar >= 0.5 {
        RegimeProfileBucket::AllWeather
    } else if eval.trimmed_mean_net_return_pct > 0.0 && eval.worst_max_drawdown_pct >= 5.0 {
        RegimeProfileBucket::TrendCapture
    } else if eval.worst_max_drawdown_pct < 5.0 && eval.sortino >= 0.0 {
        RegimeProfileBucket::Defensive
    } else {
        RegimeProfileBucket::Opportunistic
    }
}

/// Build an [`ArchiveElite`] entry from a multi-window [`PoolEvaluation`].
pub fn elite_from_pool_evaluation(
    bundle_hash: ContentHash,
    root_bundle_hash: Option<ContentHash>,
    eval: &PoolEvaluation,
) -> ArchiveElite {
    let cell = MapElitesCell {
        trade_frequency: classify_trade_frequency(eval.mean_trades_per_window),
        regime_profile: classify_regime_profile(eval),
    };
    ArchiveElite {
        bundle_hash,
        root_bundle_hash,
        cell,
        fitness: eval.composite_fitness,
        trimmed_mean_net_return_pct: eval.trimmed_mean_net_return_pct,
        sortino: eval.sortino,
        calmar: eval.calmar,
        profitable_fraction: eval.profitable_fraction,
        mean_trades_per_window: eval.mean_trades_per_window,
        window_count: eval.outcomes.len(),
        updated_at: Utc::now(),
    }
}

/// In-memory view of the `(trade_frequency × regime_profile)` MAP-Elites grid.
#[derive(Debug, Clone, Default)]
pub struct MapElitesArchive {
    cells: HashMap<MapElitesCell, ArchiveElite>,
}

impl MapElitesArchive {
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert `candidate` if its cell is empty or its fitness beats the cell incumbent.
    pub fn try_insert(&mut self, candidate: ArchiveElite) -> InsertOutcome {
        match self.cells.get(&candidate.cell) {
            None => {
                self.cells.insert(candidate.cell, candidate);
                InsertOutcome::InsertedNewCell
            }
            Some(existing) if !existing.fitness.is_finite() || candidate.fitness > existing.fitness + FITNESS_EPS => {
                let previous_hash = existing.bundle_hash;
                let previous_fitness = existing.fitness;
                self.cells.insert(candidate.cell, candidate);
                InsertOutcome::ReplacedElite {
                    previous_hash,
                    previous_fitness,
                }
            }
            Some(existing) => InsertOutcome::RejectedByElite {
                incumbent_hash: existing.bundle_hash,
                incumbent_fitness: existing.fitness,
            },
        }
    }

    pub fn get(&self, cell: &MapElitesCell) -> Option<&ArchiveElite> {
        self.cells.get(cell)
    }

    /// True if inserting `candidate` would fill an empty cell or beat the cell incumbent.
    pub fn would_improve_cell(&self, cell: &MapElitesCell, fitness: f64) -> bool {
        if !fitness.is_finite() {
            return false;
        }
        match self.cells.get(cell) {
            None => true,
            Some(existing) => !existing.fitness.is_finite() || fitness > existing.fitness + FITNESS_EPS,
        }
    }

    /// Return all occupied elites ordered deterministically by cell coordinates.
    pub fn elites(&self) -> Vec<&ArchiveElite> {
        let mut out: Vec<&ArchiveElite> = self.cells.values().collect();
        out.sort_by_key(|e| e.cell);
        out
    }

    pub fn best_elite(&self) -> Option<&ArchiveElite> {
        self.cells
            .values()
            .filter(|e| e.fitness.is_finite())
            .max_by(|a, b| a.fitness.total_cmp(&b.fitness))
    }

    /// Fraction of the 12 behavioral cells currently occupied.
    pub fn coverage(&self) -> f64 {
        self.cells.len() as f64 / MAP_ELITES_CELL_COUNT as f64
    }

    /// Deterministically sample up to `m` elites from distinct occupied cells.
    pub fn sample_parents(&self, m: usize, rng_seed: u64) -> Vec<&ArchiveElite> {
        if m == 0 || self.cells.is_empty() {
            return Vec::new();
        }
        let mut ordered = self.elites();
        let mut rng = ChaCha20Rng::seed_from_u64(rng_seed);
        ordered.shuffle(&mut rng);
        ordered.truncate(m);
        ordered
    }
}

fn root_key(root_bundle_hash: Option<ContentHash>) -> String {
    root_bundle_hash.map(|h| h.to_hex()).unwrap_or_default()
}

/// Insert or replace an elite in `autooptimizer_map_elites` only if the cell is
/// empty or `elite.fitness` strictly beats the incumbent cell fitness.
pub async fn upsert_archive_elite(pool: &SqlitePool, elite: &ArchiveElite) -> Result<InsertOutcome> {
    let root = root_key(elite.root_bundle_hash);
    let tf = elite.cell.trade_frequency.as_str();
    let rp = elite.cell.regime_profile.as_str();

    let existing = sqlx::query(
        "SELECT bundle_hash, fitness FROM autooptimizer_map_elites \
         WHERE root_bundle_hash = ? AND trade_frequency = ? AND regime_profile = ?",
    )
    .bind(&root)
    .bind(tf)
    .bind(rp)
    .fetch_optional(pool)
    .await
    .context("query existing map_elites cell")?;

    let outcome = if let Some(row) = existing {
        let prev_hex: String = row.try_get("bundle_hash")?;
        let prev_hash = ContentHash::from_hex(&prev_hex).context("parse incumbent bundle_hash")?;
        let prev_fitness: f64 = row.try_get("fitness")?;
        if prev_fitness.is_finite() && elite.fitness <= prev_fitness + FITNESS_EPS {
            return Ok(InsertOutcome::RejectedByElite {
                incumbent_hash: prev_hash,
                incumbent_fitness: prev_fitness,
            });
        }
        InsertOutcome::ReplacedElite {
            previous_hash: prev_hash,
            previous_fitness: prev_fitness,
        }
    } else {
        InsertOutcome::InsertedNewCell
    };

    sqlx::query(
        "INSERT OR REPLACE INTO autooptimizer_map_elites (
            root_bundle_hash, trade_frequency, regime_profile, bundle_hash,
            fitness, trimmed_mean_net_return_pct, sortino, calmar,
            profitable_fraction, mean_trades_per_window, window_count, updated_at
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&root)
    .bind(tf)
    .bind(rp)
    .bind(elite.bundle_hash.to_hex())
    .bind(elite.fitness)
    .bind(elite.trimmed_mean_net_return_pct)
    .bind(elite.sortino)
    .bind(elite.calmar)
    .bind(elite.profitable_fraction)
    .bind(elite.mean_trades_per_window)
    .bind(elite.window_count as i64)
    .bind(elite.updated_at.to_rfc3339())
    .execute(pool)
    .await
    .context("upsert map_elites cell")?;

    Ok(outcome)
}

/// Load the MAP-Elites archive for `root_bundle_hash` (`None` uses the default root key).
pub async fn load_archive(
    pool: &SqlitePool,
    root_bundle_hash: Option<&ContentHash>,
) -> Result<MapElitesArchive> {
    let root = root_key(root_bundle_hash.copied());
    let rows = sqlx::query(
        "SELECT root_bundle_hash, trade_frequency, regime_profile, bundle_hash,
                fitness, trimmed_mean_net_return_pct, sortino, calmar,
                profitable_fraction, mean_trades_per_window, window_count, updated_at
         FROM autooptimizer_map_elites
         WHERE root_bundle_hash = ?",
    )
    .bind(&root)
    .fetch_all(pool)
    .await
    .context("load map_elites archive")?;

    let mut archive = MapElitesArchive::new();
    for row in rows {
        let root_hex: String = row.try_get("root_bundle_hash")?;
        let tf_raw: String = row.try_get("trade_frequency")?;
        let rp_raw: String = row.try_get("regime_profile")?;
        let bundle_hex: String = row.try_get("bundle_hash")?;
        let updated_raw: String = row.try_get("updated_at")?;
        let window_count_i64: i64 = row.try_get("window_count")?;

        let parsed_root = if root_hex.is_empty() {
            None
        } else {
            Some(ContentHash::from_hex(&root_hex).context("parse map_elites root_bundle_hash")?)
        };
        let cell = MapElitesCell {
            trade_frequency: TradeFrequencyBucket::from_str(&tf_raw)?,
            regime_profile: RegimeProfileBucket::from_str(&rp_raw)?,
        };
        let updated_at = DateTime::parse_from_rfc3339(&updated_raw)
            .with_context(|| format!("parse map_elites updated_at '{updated_raw}'"))?
            .with_timezone(&Utc);

        let elite = ArchiveElite {
            bundle_hash: ContentHash::from_hex(&bundle_hex).context("parse map_elites bundle_hash")?,
            root_bundle_hash: parsed_root,
            cell,
            fitness: row.try_get("fitness")?,
            trimmed_mean_net_return_pct: row.try_get("trimmed_mean_net_return_pct")?,
            sortino: row.try_get("sortino")?,
            calmar: row.try_get("calmar")?,
            profitable_fraction: row.try_get("profitable_fraction")?,
            mean_trades_per_window: row.try_get("mean_trades_per_window")?,
            window_count: usize::try_from(window_count_i64.max(0)).unwrap_or(0),
            updated_at,
        };
        archive.cells.insert(cell, elite);
    }
    Ok(archive)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autooptimizer::lineage::ensure_lineage_schema;
    use crate::autooptimizer::pool_eval::WindowOutcome;
    use sqlx::sqlite::SqlitePoolOptions;

    fn hash(byte: u8) -> ContentHash {
        ContentHash::from_hex(&hex::encode([byte; 32])).expect("valid hash")
    }

    fn bear_flat_eval() -> PoolEvaluation {
        PoolEvaluation {
            outcomes: vec![
                WindowOutcome {
                    scenario_id: "w1".into(),
                    net_return_pct: 0.1,
                    sharpe: 0.2,
                    max_drawdown_pct: 0.5,
                    n_trades: 1,
                    regime_label: Some("bear_2022".into()),
                },
                WindowOutcome {
                    scenario_id: "w2".into(),
                    net_return_pct: -0.1,
                    sharpe: -0.1,
                    max_drawdown_pct: 0.4,
                    n_trades: 1,
                    regime_label: Some("bull_2024".into()),
                },
            ],
            profitable_fraction: 0.5,
            mean_net_return_pct: 0.0,
            trimmed_mean_net_return_pct: 0.0,
            sortino: 0.0,
            calmar: 0.0,
            worst_max_drawdown_pct: 0.5,
            mean_trades_per_window: 1.0,
            composite_fitness: 0.0,
            noise_floor: 0.0,
            wins_vs_parent: 0,
        }
    }

    fn trend_capture_eval() -> PoolEvaluation {
        PoolEvaluation {
            outcomes: vec![
                WindowOutcome {
                    scenario_id: "w1".into(),
                    net_return_pct: -2.0,
                    sharpe: -0.5,
                    max_drawdown_pct: 9.0,
                    n_trades: 18,
                    regime_label: Some("bear_2022".into()),
                },
                WindowOutcome {
                    scenario_id: "w2".into(),
                    net_return_pct: 12.0,
                    sharpe: 2.1,
                    max_drawdown_pct: 4.0,
                    n_trades: 22,
                    regime_label: Some("bull_2024".into()),
                },
            ],
            profitable_fraction: 0.5,
            mean_net_return_pct: 5.0,
            trimmed_mean_net_return_pct: 5.0,
            sortino: 3.5,
            calmar: 0.55,
            worst_max_drawdown_pct: 9.0,
            mean_trades_per_window: 20.0,
            composite_fitness: 7.0,
            noise_floor: 0.0,
            wins_vs_parent: 0,
        }
    }

    #[test]
    fn defensive_and_trend_capture_variants_coexist_without_overwriting() {
        let mut archive = MapElitesArchive::new();
        let defensive = elite_from_pool_evaluation(hash(0x11), None, &bear_flat_eval());
        let trend = elite_from_pool_evaluation(hash(0x22), None, &trend_capture_eval());

        assert_eq!(defensive.cell.trade_frequency, TradeFrequencyBucket::Low);
        assert_eq!(defensive.cell.regime_profile, RegimeProfileBucket::Defensive);
        assert_eq!(trend.cell.trade_frequency, TradeFrequencyBucket::High);
        assert_eq!(trend.cell.regime_profile, RegimeProfileBucket::TrendCapture);

        assert_eq!(archive.try_insert(defensive), InsertOutcome::InsertedNewCell);
        assert_eq!(archive.try_insert(trend), InsertOutcome::InsertedNewCell);
        assert_eq!(archive.elites().len(), 2);
        assert!((archive.coverage() - (2.0 / 12.0)).abs() < 1e-12);
    }

    #[test]
    fn same_cell_replaces_only_on_strict_improvement() {
        let mut archive = MapElitesArchive::new();
        let first = elite_from_pool_evaluation(hash(0x01), None, &trend_capture_eval());
        assert_eq!(archive.try_insert(first.clone()), InsertOutcome::InsertedNewCell);

        let mut weaker = first.clone();
        weaker.bundle_hash = hash(0x02);
        weaker.fitness = first.fitness - 0.1;
        assert_eq!(
            archive.try_insert(weaker),
            InsertOutcome::RejectedByElite {
                incumbent_hash: hash(0x01),
                incumbent_fitness: first.fitness,
            }
        );

        let mut stronger = first.clone();
        stronger.bundle_hash = hash(0x03);
        stronger.fitness = first.fitness + 0.5;
        assert_eq!(
            archive.try_insert(stronger),
            InsertOutcome::ReplacedElite {
                previous_hash: hash(0x01),
                previous_fitness: first.fitness,
            }
        );
        assert_eq!(archive.get(&first.cell).unwrap().bundle_hash, hash(0x03));
    }

    #[test]
    fn sample_parents_is_deterministic_and_diverse() {
        let mut archive = MapElitesArchive::new();
        archive.try_insert(elite_from_pool_evaluation(hash(0x11), None, &bear_flat_eval()));
        archive.try_insert(elite_from_pool_evaluation(hash(0x22), None, &trend_capture_eval()));

        let s1 = archive.sample_parents(2, 42);
        let s2 = archive.sample_parents(2, 42);
        assert_eq!(s1.len(), 2);
        assert_eq!(
            s1.iter().map(|e| e.bundle_hash).collect::<Vec<_>>(),
            s2.iter().map(|e| e.bundle_hash).collect::<Vec<_>>()
        );
        let hashes: std::collections::HashSet<_> = s1.iter().map(|e| e.bundle_hash).collect();
        assert!(hashes.contains(&hash(0x11)));
        assert!(hashes.contains(&hash(0x22)));
    }

    #[tokio::test]
    async fn sqlite_round_trip_preserves_niches_and_root_scoping() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        ensure_lineage_schema(&pool).await.unwrap();

        let root_a = hash(0xAA);
        let root_b = hash(0xBB);
        let defensive = elite_from_pool_evaluation(hash(0x11), Some(root_a), &bear_flat_eval());
        let trend = elite_from_pool_evaluation(hash(0x22), Some(root_a), &trend_capture_eval());
        let other_root = elite_from_pool_evaluation(hash(0x33), Some(root_b), &trend_capture_eval());

        assert_eq!(
            upsert_archive_elite(&pool, &defensive).await.unwrap(),
            InsertOutcome::InsertedNewCell
        );
        assert_eq!(
            upsert_archive_elite(&pool, &trend).await.unwrap(),
            InsertOutcome::InsertedNewCell
        );
        assert_eq!(
            upsert_archive_elite(&pool, &other_root).await.unwrap(),
            InsertOutcome::InsertedNewCell
        );

        let loaded_a = load_archive(&pool, Some(&root_a)).await.unwrap();
        assert_eq!(loaded_a.elites().len(), 2);
        assert_eq!(loaded_a.best_elite().unwrap().bundle_hash, hash(0x22));

        let loaded_b = load_archive(&pool, Some(&root_b)).await.unwrap();
        assert_eq!(loaded_b.elites().len(), 1);
        assert_eq!(loaded_b.elites()[0].bundle_hash, hash(0x33));
    }
}
