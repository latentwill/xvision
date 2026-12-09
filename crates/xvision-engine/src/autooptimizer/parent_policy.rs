use anyhow::Result;
use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha20Rng;
use serde::{Deserialize, Serialize};

use super::content_hash::ContentHash;
use super::lineage::{LineageNode, LineageStatus, LineageStore};
use super::map_elites::load_archive;
use super::mutator_ladder::read_node_delta_sharpe;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ScoreField {
    Sharpe,
    ProfitFactor,
    NetReturn,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ParentPolicy {
    RoundRobin,
    TopK { k: usize, score_field: ScoreField },
    EpsilonGreedy { epsilon: f64, score_field: ScoreField },
    MapElites,
}

/// Returns up to `m` active leaf nodes from `lineage` according to `policy`.
/// `rng_seed` makes stochastic choices reproducible across calls.
pub async fn select_parents(
    policy: &ParentPolicy,
    lineage: &LineageStore,
    m: usize,
    rng_seed: u64,
) -> Result<Vec<LineageNode>> {
    select_parents_for_root(policy, lineage, None, m, rng_seed).await
}

/// Returns up to `m` active leaf nodes from `lineage`, optionally scoped to
/// the lineage subtree rooted at `root_hash`.
pub async fn select_parents_for_root(
    policy: &ParentPolicy,
    lineage: &LineageStore,
    root_hash: Option<&ContentHash>,
    m: usize,
    rng_seed: u64,
) -> Result<Vec<LineageNode>> {
    if m == 0 {
        return Ok(vec![]);
    }
    let mut leaves = match root_hash {
        Some(root) => lineage.active_leaves_for_root(root).await?,
        None => lineage.active_leaves().await?,
    };
    if leaves.is_empty() {
        if let Some(root) = root_hash {
            if let Some(root_node) = lineage.get(root).await? {
                if root_node.status == super::lineage::LineageStatus::Active {
                    leaves.push(root_node);
                }
            }
        }
    }
    if leaves.is_empty() {
        return Ok(vec![]);
    }
    Ok(match policy {
        ParentPolicy::RoundRobin => round_robin(leaves, m, rng_seed),
        ParentPolicy::TopK { k, score_field } => {
            let sorted = sort_by_real_score(leaves, score_field, lineage).await;
            top_k_select(sorted, m, *k)
        }
        ParentPolicy::EpsilonGreedy { epsilon, score_field } => {
            let sorted = sort_by_real_score(leaves, score_field, lineage).await;
            epsilon_greedy_select(sorted, m, *epsilon, rng_seed)
        }
        ParentPolicy::MapElites => {
            map_elites_select(leaves, lineage, root_hash, m, rng_seed).await?
        }
    })
}

async fn map_elites_select(
    leaves: Vec<LineageNode>,
    lineage: &LineageStore,
    root_hash: Option<&ContentHash>,
    m: usize,
    rng_seed: u64,
) -> Result<Vec<LineageNode>> {
    let archive = load_archive(&lineage.pool, root_hash).await?;
    let sampled = archive.sample_parents(m, rng_seed);
    let mut selected = Vec::with_capacity(m);
    let mut seen = std::collections::HashSet::new();

    for elite in sampled {
        if let Some(node) = lineage.get(&elite.bundle_hash).await? {
            if node.status == LineageStatus::Active && seen.insert(node.bundle_hash) {
                selected.push(node);
            }
        }
    }

    if selected.len() < m {
        let mut remaining: Vec<LineageNode> = leaves
            .into_iter()
            .filter(|n| !seen.contains(&n.bundle_hash))
            .collect();
        if !remaining.is_empty() {
            remaining.sort_by_key(|n| n.created_at);
            for node in remaining {
                if selected.len() >= m {
                    break;
                }
                if seen.insert(node.bundle_hash) {
                    selected.push(node);
                }
            }
        }
    }

    Ok(selected)
}

/// Score a node using recorded gate scores (`autooptimizer_gate_records`) when
/// available, then `mutator_attribution.delta_sharpe`, then `diversity_score`,
/// and finally `hash_proxy_score` for un-evaluated root nodes.
async fn fetch_node_score(node: &LineageNode, field: &ScoreField, pool: &sqlx::SqlitePool) -> f64 {
    let gate_row = sqlx::query_as::<_, (Option<f64>, Option<f64>, Option<f64>, Option<f64>)>(
        "SELECT child_day_score, child_holdout_score, delta_day, delta_holdout \
         FROM autooptimizer_gate_records WHERE bundle_hash = ?",
    )
    .bind(node.bundle_hash.to_hex())
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();

    if let Some((child_day, child_holdout, delta_day, delta_holdout)) = gate_row {
        let combined = match field {
            ScoreField::NetReturn | ScoreField::ProfitFactor => {
                match (child_day, child_holdout) {
                    (Some(d), Some(h)) if d.is_finite() && h.is_finite() => Some(0.5 * d + 0.5 * h),
                    (Some(d), _) if d.is_finite() => Some(d),
                    (_, Some(h)) if h.is_finite() => Some(h),
                    _ => delta_day.or(delta_holdout),
                }
            }
            ScoreField::Sharpe => match (child_day, child_holdout) {
                (Some(d), Some(h)) if d.is_finite() && h.is_finite() => Some(0.5 * d + 0.5 * h),
                _ => delta_day.or(delta_holdout),
            },
        };
        if let Some(score) = combined.filter(|s| s.is_finite()) {
            return score;
        }
    }

    match read_node_delta_sharpe(pool, &node.bundle_hash).await {
        Ok(Some(ds)) if ds.is_finite() => ds,
        _ => node.diversity_score.unwrap_or_else(|| hash_proxy_score(node)),
    }
}

/// Last-resort tiebreak: a stable proxy score from the first 8 bytes of
/// bundle_hash (big-endian u64 normalized to [0.0, 1.0]). Used ONLY when no
/// real `delta_sharpe` is stored (root nodes, unevaluated candidates).
fn hash_proxy_score(node: &LineageNode) -> f64 {
    let b = node.bundle_hash.as_bytes();
    let hi = u64::from_be_bytes(b[..8].try_into().expect("bundle_hash is 32 bytes"));
    hi as f64 / u64::MAX as f64
}

async fn sort_by_real_score(
    leaves: Vec<LineageNode>,
    field: &ScoreField,
    lineage: &LineageStore,
) -> Vec<LineageNode> {
    // Fetch all scores concurrently, then sort. A fetch failure degrades to the
    // fallback score (0.0 / diversity / hash-proxy) — never fail parent selection.
    let mut scored: Vec<(LineageNode, f64)> = Vec::with_capacity(leaves.len());
    for node in leaves {
        let score = fetch_node_score(&node, field, &lineage.pool).await;
        scored.push((node, score));
    }
    // Sort descending by score: higher delta_sharpe first.
    scored.sort_by(|(_, sa), (_, sb)| sb.partial_cmp(sa).unwrap_or(std::cmp::Ordering::Equal));
    scored.into_iter().map(|(n, _)| n).collect()
}

fn round_robin(leaves: Vec<LineageNode>, m: usize, rng_seed: u64) -> Vec<LineageNode> {
    assert!(!leaves.is_empty());
    assert!(m > 0);
    let mut ordered = leaves;
    ordered.sort_by_key(|n| n.created_at);
    let len = ordered.len();
    let start = (rng_seed as usize) % len;
    let take = m.min(len);
    let mut result = Vec::with_capacity(take);
    let mut i = 0;
    while i < take {
        result.push(ordered[(start + i) % len].clone());
        i += 1;
    }
    result
}

fn top_k_select(sorted: Vec<LineageNode>, m: usize, k: usize) -> Vec<LineageNode> {
    sorted.into_iter().take(m.min(k)).collect()
}

fn epsilon_greedy_select(
    sorted: Vec<LineageNode>,
    m: usize,
    epsilon: f64,
    rng_seed: u64,
) -> Vec<LineageNode> {
    assert!(!sorted.is_empty());
    assert!((0.0..=1.0).contains(&epsilon));
    let mut rng = ChaCha20Rng::seed_from_u64(rng_seed);
    let mut candidates = sorted;
    let take = m.min(candidates.len());
    let mut result = Vec::with_capacity(take);
    let mut i = 0;
    while i < take {
        let idx = if rng.gen::<f64>() < epsilon {
            rng.gen_range(0..candidates.len())
        } else {
            0
        };
        result.push(candidates.remove(idx));
        i += 1;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use sqlx::sqlite::SqlitePoolOptions;

    use crate::autooptimizer::content_hash::ContentHash;
    use crate::autooptimizer::gate::GateVerdict;
    use crate::autooptimizer::lineage::{ensure_lineage_schema, LineageStatus};
    use crate::autooptimizer::mutator_ladder::{record_outcome, record_proposal};

    async fn fresh_pool() -> sqlx::SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("open in-memory sqlite");
        ensure_lineage_schema(&pool).await.expect("ensure lineage schema");
        // Also provision the mutator_attribution table (part of lineage schema).
        // ensure_lineage_schema creates lineage_nodes + mutator_attribution.
        pool
    }

    fn make_node(hash_seed: u8, parent: Option<ContentHash>) -> LineageNode {
        // Build a deterministic ContentHash by filling all 32 bytes with hash_seed.
        let bytes = [hash_seed; 32];
        let hex = hex::encode(bytes);
        LineageNode {
            bundle_hash: ContentHash::from_hex(&hex).expect("valid hex"),
            parent_hash: parent,
            gate_verdict: GateVerdict::Pass,
            status: LineageStatus::Active,
            cycle_id: Some("cycle-test".into()),
            created_at: Utc::now(),
            diversity_score: None,
            mutation_diff_json: None,
            seed: None,
            data_window_json: None,
            objective: None,
        }
    }

    /// Task 13 core test: a lineage with a root (no recorded outcome) and an
    /// improved child (higher stored delta_sharpe). Both are active leaves.
    /// `TopK { k:1 }` must return the CHILD (real metric dominates).
    ///
    /// With the old hash-proxy stub, this was pseudo-random/wrong and could
    /// return the root by accident (depending on hash bytes).
    #[tokio::test]
    async fn top_k_returns_child_with_higher_delta_sharpe() {
        let pool = fresh_pool().await;
        let lineage = LineageStore::new(pool.clone());

        let root = make_node(0xAA, None);
        let _child = make_node(0xBB, Some(root.bundle_hash));

        // Insert both as active leaves. With both active and child having a parent,
        // `active_leaves` returns them both (active with no active children).
        // We insert child ONLY (root has an active child — child itself), so root
        // would NOT be an active leaf. To make both leaves, use sibling nodes.
        //
        // Strategy: insert root as a leaf and child as an unrelated root (same
        // depth — sibling roots in the lineage). Both are active; neither is the
        // parent of the other.
        let root2 = make_node(0xAA, None);
        let child2 = LineageNode {
            bundle_hash: make_node(0xBB, None).bundle_hash, // no parent → sibling root
            parent_hash: None,
            ..make_node(0xBB, None)
        };

        lineage.insert(&root2).await.expect("insert root");
        lineage.insert(&child2).await.expect("insert child");

        // Record a lower delta_sharpe for root2 (worse) and a higher one for child2 (better).
        // record_proposal must be called first since record_outcome does UPDATE.
        record_proposal(&pool, &root2.bundle_hash, "mock", "mock", "v1")
            .await
            .expect("record_proposal root");
        record_outcome(&pool, &root2.bundle_hash, 0.10)
            .await
            .expect("record_outcome root — lower score");

        record_proposal(&pool, &child2.bundle_hash, "mock", "mock", "v1")
            .await
            .expect("record_proposal child");
        record_outcome(&pool, &child2.bundle_hash, 0.80)
            .await
            .expect("record_outcome child — higher score");

        // TopK{k:1} must pick the node with the HIGHER delta_sharpe.
        let policy = ParentPolicy::TopK {
            k: 1,
            score_field: ScoreField::Sharpe,
        };
        let result = select_parents(&policy, &lineage, 1, 42)
            .await
            .expect("select_parents");

        assert_eq!(result.len(), 1, "expected exactly 1 parent selected");
        assert_eq!(
            result[0].bundle_hash, child2.bundle_hash,
            "TopK must pick the child (higher delta_sharpe=0.80) not the root (0.10). \
             With the old hash-proxy stub this was pseudo-random/wrong."
        );
    }

    #[tokio::test]
    async fn map_elites_selects_distinct_niches_over_single_sharpe_leader() {
        use crate::autooptimizer::map_elites::{
            upsert_archive_elite, ArchiveElite, MapElitesCell, RegimeProfileBucket,
            TradeFrequencyBucket,
        };

        let pool = fresh_pool().await;
        let lineage = LineageStore::new(pool.clone());

        let root = make_node(0x01, None);
        let defensive = make_node(0x02, Some(root.bundle_hash));
        let trend = make_node(0x03, Some(root.bundle_hash));
        let same_cell_runner_up = make_node(0x04, Some(root.bundle_hash));

        for node in [&root, &defensive, &trend, &same_cell_runner_up] {
            lineage.insert(node).await.expect("insert node");
            record_proposal(&pool, &node.bundle_hash, "mock", "mock", "v1")
                .await
                .expect("record_proposal");
        }
        // Suppose defensive and runner_up have highest single-window delta_sharpe,
        // while trend has lower single-window delta_sharpe.
        record_outcome(&pool, &defensive.bundle_hash, 2.0).await.unwrap();
        record_outcome(&pool, &same_cell_runner_up.bundle_hash, 1.8).await.unwrap();
        record_outcome(&pool, &trend.bundle_hash, 0.4).await.unwrap();

        upsert_archive_elite(
            &pool,
            &ArchiveElite {
                bundle_hash: defensive.bundle_hash,
                root_bundle_hash: Some(root.bundle_hash),
                cell: MapElitesCell {
                    trade_frequency: TradeFrequencyBucket::Low,
                    regime_profile: RegimeProfileBucket::Defensive,
                },
                fitness: 3.0,
                trimmed_mean_net_return_pct: 0.2,
                sortino: 1.0,
                calmar: 0.2,
                profitable_fraction: 0.5,
                mean_trades_per_window: 1.0,
                window_count: 15,
                updated_at: Utc::now(),
            },
        )
        .await
        .unwrap();

        upsert_archive_elite(
            &pool,
            &ArchiveElite {
                bundle_hash: trend.bundle_hash,
                root_bundle_hash: Some(root.bundle_hash),
                cell: MapElitesCell {
                    trade_frequency: TradeFrequencyBucket::High,
                    regime_profile: RegimeProfileBucket::TrendCapture,
                },
                fitness: 6.0,
                trimmed_mean_net_return_pct: 4.0,
                sortino: 2.0,
                calmar: 0.6,
                profitable_fraction: 0.6,
                mean_trades_per_window: 20.0,
                window_count: 15,
                updated_at: Utc::now(),
            },
        )
        .await
        .unwrap();

        let selected = select_parents_for_root(
            &ParentPolicy::MapElites,
            &lineage,
            Some(&root.bundle_hash),
            2,
            7,
        )
        .await
        .unwrap();

        let hashes: std::collections::HashSet<_> = selected.iter().map(|n| n.bundle_hash).collect();
        assert_eq!(hashes.len(), 2);
        assert!(hashes.contains(&defensive.bundle_hash));
        assert!(hashes.contains(&trend.bundle_hash));
    }
}
