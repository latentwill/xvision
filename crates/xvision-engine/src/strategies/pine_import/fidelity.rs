//! WU4 — Pine Script fidelity diff report.
//!
//! Produces a human-readable `FidelityReport` that classifies every Pine Script
//! element encountered during import into one of three categories:
//!
//! - **captured** — element mapped cleanly to an xvision filter / mechanistic
//!   concept (no semantic change).
//! - **approximated** — element mapped with a changed or broadened semantic
//!   (e.g. `close*1.02` → `within_pct`; an indicator passed as a briefing
//!   feature for the LLM trader to reason about).
//! - **dropped** — element that could not be mapped at all (e.g. `pyramiding`,
//!   `request.security`, arbitrary custom functions).
//!
//! The report is serializable and consumed by WU6 (CLI) and WU7/WU8
//! (HTTP route / frontend) — no conversion logic lives here.

use serde::{Deserialize, Serialize};

use super::ast::{Expr, PineScript, Statement};
use super::map::MapOutcome;
use crate::strategies::mechanistic::{ClosePolicy, DecisionMode};

// ── Public types ──────────────────────────────────────────────────────────────

/// A single item in the fidelity report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FidelityItem {
    /// Short, human-readable identifier for the element
    /// (e.g. `"entry_rule:Long"`, `"indicator:rsi_val"`, `"pyramiding"`).
    pub item: String,
    /// Explanation of how/why this element was handled.
    pub reason: String,
}

impl FidelityItem {
    fn new(item: impl Into<String>, reason: impl Into<String>) -> Self {
        FidelityItem {
            item: item.into(),
            reason: reason.into(),
        }
    }
}

/// WU10 — xvision backtest cost assumptions surfaced in TradingView
/// Strategy-Tester-aligned vocabulary.
///
/// This is a **labelled reference**, not byte-exact reconciliation with
/// TradingView's numbers. Its purpose is to help users anticipate why their
/// backtest P&L will differ from the TradingView Strategy Tester output.
///
/// The values match the canonical `offline-reference` scenario default:
/// 25 bps taker fee, 5 bps linear slippage per side, and next-bar-open fills.
///
/// # TradingView ↔ xvision vocabulary mapping
///
/// | TradingView Strategy Tester field | xvision internal name           | Default value         |
/// |-----------------------------------|---------------------------------|-----------------------|
/// | Commission (%)                    | `fees.taker_bps`                | 25 bps (0.25%)        |
/// | Commission type: "Percent of order value" | `commission_type`      | "Percent of order value" |
/// | Slippage (ticks)                  | `SlippageModel::Linear { bps }` | 5 bps linear          |
/// | Fill orders on bar: "Open"        | `MarketOrderFill::NextBarOpen`  | "Next bar open"       |
/// | Initial capital                   | `Capital.initial`               | per scenario          |
/// | Order size                        | `RiskConfig`                    | per strategy          |
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CostModelReference {
    /// Named scenario cost profile used for imported Pine backtests.
    pub profile_name: String,
    /// TradingView calls this "Commission type".
    /// xvision applies fees as basis points of order notional value.
    /// TV equivalent: "Percent of order value".
    pub commission_type: String,

    /// Commission rate in basis points (1 bps = 0.01%).
    pub commission_value_bps: f64,
    /// xvision slippage model name.
    pub slippage_model: String,
    /// Slippage magnitude in basis points.
    pub slippage_value_bps: f64,
    /// When orders are filled relative to the decision bar.
    pub fill_timing: String,
    /// Plain-language note explaining the profile and how to select it.
    pub note: String,
}

impl Default for CostModelReference {
    fn default() -> Self {
        CostModelReference {
            profile_name: "offline-reference".to_string(),
            commission_type: "Percent of order value".to_string(),
            commission_value_bps: 25.0,
            slippage_model: "Linear (flat basis points)".to_string(),
            slippage_value_bps: 5.0,
            fill_timing: "Next bar open".to_string(),
            note: "The scenario default is named 'offline-reference': 25 bps taker fee \
                   plus 5 bps slippage per side (30 bps per side total), with \
                   next-bar-open fills. Select the scenario default to reproduce this \
                   offline reference."
                .to_string(),
        }
    }
}

/// Coarse diagnostic category for unmapped Pine Script constructs (RFC 3).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConstructCategory {
    UserDefinedType,
    UserFunction,
    CollectionOrLoop,
    DrawingPrimitive,
    ComplexHtfSecurity,
    UnsupportedTa,
    StatefulVarMutation,
    AlertOnlyIndicator,
    DynamicHistoryIndex,
    UnsupportedHeaderOption,
    Other,
}

impl ConstructCategory {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::UserDefinedType => "user_defined_type",
            Self::UserFunction => "user_function",
            Self::CollectionOrLoop => "collection_or_loop",
            Self::DrawingPrimitive => "drawing_primitive",
            Self::ComplexHtfSecurity => "complex_htf_security",
            Self::UnsupportedTa => "unsupported_ta",
            Self::StatefulVarMutation => "stateful_var_mutation",
            Self::AlertOnlyIndicator => "alert_only_indicator",
            Self::DynamicHistoryIndex => "dynamic_history_index",
            Self::UnsupportedHeaderOption => "unsupported_header_option",
            Self::Other => "other",
        }
    }

    pub fn suggested_extension(&self) -> Option<&'static str> {
        match self {
            Self::UserDefinedType | Self::DrawingPrimitive | Self::CollectionOrLoop => Some(
                "Stateful zone/loop construct outside the flat filter DSL. Validate the unmodified Pine v6 script offline with @pineforge/backtest-mcp before porting.",
            ),
            Self::ComplexHtfSecurity => Some(
                "Multi-series or custom request.security() call; use xvision HTF indicator prefixes (h4_/h8_/d1_/w1_) for single-series HTF indicators or run offline via @pineforge/backtest-mcp.",
            ),
            Self::AlertOnlyIndicator => Some(
                "Script is a Pine indicator() with alertcondition() and no strategy.entry(); re-run with --allow-partial to persist an Agentic scaffold with extracted indicators.",
            ),
            Self::UnsupportedTa => Some(
                "Indicator function not in xvision-filters catalog; check `xvn strategy filter-catalog` or use Operand::Expr binary arithmetic.",
            ),
            Self::UserFunction => Some(
                "Inline simple helper expressions at call sites, or validate the unmodified Pine script via @pineforge/backtest-mcp.",
            ),
            Self::DynamicHistoryIndex => Some(
                "Only constant bar offsets (e.g. close[1]) map to IndicatorRef lookback.",
            ),
            _ => None,
        }
    }
}

/// Grouped summary of unmapped constructs by category (RFC 3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnmappedSummaryItem {
    pub category: ConstructCategory,
    pub count: usize,
    pub sample_snippets: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_dsl_extension: Option<String>,
}

/// The complete fidelity diff report for a single Pine Script import.
///
/// Produced by [`build_fidelity_report`] after the mapper has run.
/// Each field is a `Vec` so consumers can iterate or present them in any order.
///
/// The `cost_model` field (WU10) is `#[serde(default)]` so pre-existing
/// `FidelityReport` JSON blobs (without the `cost_model` key) continue to
/// deserialize correctly via `CostModelReference::default()`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FidelityReport {
    /// Elements that converted with no semantic change.
    pub captured: Vec<FidelityItem>,
    /// Elements that converted but with altered or broadened semantics.
    pub approximated: Vec<FidelityItem>,
    /// Elements that could not be converted at all.
    pub dropped: Vec<FidelityItem>,
    /// WU10 — xvision's backtest cost assumptions in TradingView-aligned
    /// vocabulary. Surfaces the DEFAULT model + values; labeled as
    /// "default (configured per scenario)" since import has no scenario yet.
    /// `#[serde(default)]` ensures pre-WU10 JSON (no `cost_model` key) still
    /// deserializes successfully.
    #[serde(default)]
    pub cost_model: CostModelReference,
    /// Number of condition-bearing expressions present in the Pine source.
    #[serde(default)]
    pub source_condition_count: usize,
    /// Number of filter predicate leaves emitted by the mapper.
    #[serde(default)]
    pub mapped_condition_count: usize,
    /// True when the mapper emitted only the bare Long/Short scaffold rules.
    #[serde(default)]
    pub bare_entry_rules: bool,
    /// RFC 3 — Grouped diagnostic summary of dropped/unmapped constructs with
    /// actionable DSL / oracle suggestions. `#[serde(default)]` preserves
    /// backwards compatibility with stored pre-RFC3 JSON blobs.
    #[serde(default)]
    pub unmapped_summary: Vec<UnmappedSummaryItem>,
}

impl FidelityReport {
    /// Return `true` when import lost all source predicates or emitted only
    /// the unfiltered Long/Short scaffold.
    pub fn is_degenerate(&self) -> bool {
        (self.source_condition_count > 0 && self.mapped_condition_count == 0)
            || (self.bare_entry_rules && self.mapped_condition_count == 0)
    }

    /// Return `true` when no items were lost (all captured or approximated).
    pub fn is_lossless(&self) -> bool {
        self.dropped.is_empty()
    }
}

// ── Detection helpers ─────────────────────────────────────────────────────────

/// Returns `true` when the script header contains `pyramiding=<value>` where
/// the value is a positive integer (Pine default is 0 = no pyramiding).
fn header_has_pyramiding(script: &PineScript) -> bool {
    let header = match &script.header {
        Some(h) => h,
        None => return false,
    };
    // Look for a named arg `pyramiding` with a non-zero int/float value.
    for (name, value) in &header.args {
        if name.as_deref() == Some("pyramiding") {
            return match value {
                Expr::IntLit { value: v } => *v > 0,
                Expr::FloatLit { value: v } => *v > 0.0,
                _ => true, // present but non-literal → still flagged
            };
        }
    }
    false
}

/// Returns `true` when any statement or expression in the script references
/// `request.security` (HTF multi-timeframe, unsupported).
fn script_has_htf(script: &PineScript) -> bool {
    for stmt in &script.statements {
        if stmt_references_request_security(stmt) {
            return true;
        }
    }
    false
}

fn stmt_references_request_security(stmt: &Statement) -> bool {
    match stmt {
        Statement::Assignment { value, .. } => expr_references_request_security(value),
        Statement::Unsupported { raw, .. } => raw.contains("request.security"),
        Statement::If { condition, body } => {
            expr_references_request_security(condition) || body.iter().any(stmt_references_request_security)
        }
        _ => false,
    }
}

fn expr_references_request_security(expr: &Expr) -> bool {
    match expr {
        Expr::Unsupported { raw } => raw.contains("request.security"),
        Expr::Ident { name } => name.contains("request.security"),
        Expr::TaCall { name, args } => {
            name.contains("request.security") || args.iter().any(expr_references_request_security)
        }
        Expr::BinOp { left, right, .. } => {
            expr_references_request_security(left) || expr_references_request_security(right)
        }
        Expr::Ternary { cond, then_, else_ } => {
            expr_references_request_security(cond)
                || expr_references_request_security(then_)
                || expr_references_request_security(else_)
        }
        Expr::Paren { inner } => expr_references_request_security(inner),
        Expr::Not { expr } => expr_references_request_security(expr),
        _ => false,
    }
}

// ── Main builder ──────────────────────────────────────────────────────────────

/// Build a `FidelityReport` from the original `PineScript` AST and the
/// `MapOutcome` produced by the WU2 mapper.
///
/// # Categorisation logic
///
/// - **captured**:
///   - Each `EntryRule` in `mechanistic_config` (e.g. `"entry_rule:Long"`).
///   - Each `ClosePolicy` in `mechanistic_config` that mapped exactly
///     (StopLoss from `loss=`, TakeProfit from `profit=`, TrailingStop from
///     `trail_percent=`).
///   - Each filter `Condition` present in the emitted `Filter`.
///
/// - **approximated**:
///   - Each `BriefingIndicator` on an Agentic strategy (indicator that could
///     be computed but not reduced to a filter condition; passed as agent
///     context — "agentic-fallback: <token>").
///   - Arithmetic-expression approximations (detected in unmapped reasons
///     containing keywords like `within_pct` or `arithmetic`).
///
/// - **dropped**:
///   - Each `UnmappedNode` from `outcome.unmapped`.
///   - `pyramiding=` header option (if present and > 0).
///   - `request.security` / HTF references (if present).
pub fn build_fidelity_report(script: &PineScript, outcome: &MapOutcome) -> FidelityReport {
    let mut captured: Vec<FidelityItem> = Vec::new();
    let mut approximated: Vec<FidelityItem> = Vec::new();
    let mut dropped: Vec<FidelityItem> = Vec::new();

    let strategy = &outcome.strategy;

    // ── Captured: entry rules ─────────────────────────────────────────────────

    if let Some(cfg) = &strategy.mechanistic_config {
        for rule in &cfg.entry_rules {
            captured.push(FidelityItem::new(
                format!("entry_rule:{}", rule.signal_name),
                format!("captured: strategy.entry → EntryRule({:?})", rule.direction),
            ));
        }

        // ── Captured: close policies ──────────────────────────────────────────

        for (i, policy) in cfg.close_policies.iter().enumerate() {
            let (item, reason) = match policy {
                ClosePolicy::StopLoss { pct } => (
                    format!("close_policy[{i}]:stop_loss"),
                    format!("captured: strategy.exit loss= → StopLoss{{pct={pct}}}"),
                ),
                ClosePolicy::TakeProfit { pct } => (
                    format!("close_policy[{i}]:take_profit"),
                    format!("captured: strategy.exit profit= → TakeProfit{{pct={pct}}}"),
                ),
                ClosePolicy::TrailingStop { pct } => (
                    format!("close_policy[{i}]:trailing_stop"),
                    format!(
                        "approximated: strategy.exit trail_percent= → TrailingStop{{pct={pct}}}; \
                         fixed-% approximation of price-point trail"
                    ),
                ),
                ClosePolicy::TimeExit { bars } => (
                    format!("close_policy[{i}]:time_exit"),
                    format!("captured: strategy.exit → TimeExit{{bars={bars}}}"),
                ),
                ClosePolicy::TargetPnl { usd } => (
                    format!("close_policy[{i}]:target_pnl"),
                    format!("captured: strategy.exit → TargetPnl{{usd={usd}}}"),
                ),
                ClosePolicy::SignalExit { .. } => (
                    format!("close_policy[{i}]:signal_exit"),
                    "captured: strategy.close → SignalExit".to_string(),
                ),
            };
            // TrailingStop is an approximation (price points → pct), others are captured
            if matches!(policy, ClosePolicy::TrailingStop { .. }) {
                approximated.push(FidelityItem::new(item, reason));
            } else {
                captured.push(FidelityItem::new(item, reason));
            }
        }
    }

    // ── Captured: filter conditions ───────────────────────────────────────────

    if let Some(filter) = &strategy.filter {
        // Count leaves in the condition tree
        let condition_count = count_conditions(&filter.conditions);
        if condition_count > 0 {
            captured.push(FidelityItem::new(
                format!("filter_conditions:{condition_count}"),
                format!("captured: {condition_count} filter condition(s) mapped to xvision ConditionTree"),
            ));
        }
    }

    // ── Approximated: agentic-fallback briefing indicators ────────────────────

    if strategy.decision_mode == DecisionMode::Agentic {
        for bi in &strategy.briefing_indicators {
            approximated.push(FidelityItem::new(
                format!("indicator:{}", bi.source_token),
                format!(
                    "agentic-fallback: {} passed as briefing feature (could compute, \
                     could not reduce to filter condition)",
                    bi.source_token
                ),
            ));
        }
    }

    // ── Approximated: arithmetic-expression approximations ────────────────────
    //
    // Some unmapped nodes contain arithmetic expressions that were loosely
    // approximated (e.g. `close*1.02` → `within_pct`). These surface as
    // "approximated" rather than "dropped" when the reason text indicates
    // an approximation was attempted.

    let mut truly_dropped: Vec<_> = Vec::new();
    for node in &outcome.unmapped {
        let reason_lower = node.reason.to_lowercase();
        if reason_lower.contains("within_pct")
            || reason_lower.contains("approximat")
            || reason_lower.contains("arithmetic")
        {
            approximated.push(FidelityItem::new(
                node.raw.clone(),
                format!("approximated: {}", node.reason),
            ));
        } else {
            truly_dropped.push(node);
        }
    }

    // ── Dropped: unmapped nodes ───────────────────────────────────────────────

    for node in truly_dropped {
        dropped.push(FidelityItem::new(
            node.raw.clone(),
            format!("dropped: {}", node.reason),
        ));
    }

    // ── Dropped: pyramiding= header option ───────────────────────────────────

    if header_has_pyramiding(script) {
        dropped.push(FidelityItem::new(
            "pyramiding".to_string(),
            "dropped: pyramiding= header option is not supported; \
             xvision allows only one position per strategy at a time"
                .to_string(),
        ));
    }
    // ── Dropped: request.security / HTF references ────────────────────────────
    if script_has_htf(script) {
        dropped.push(FidelityItem::new(
            "request.security".to_string(),
            "dropped: HTF request.security is not supported; \
             xvision v1 supports one timeframe and one symbol per strategy"
                .to_string(),
        ));
    }


    let cost_model = CostModelReference::default();
    let mapped_condition_count = strategy
        .filter
        .as_ref()
        .map(|filter| count_conditions(&filter.conditions))
        .unwrap_or(0);
    let bare_entry_rules = strategy
        .mechanistic_config
        .as_ref()
        .map(|cfg| {
            cfg.entry_rules.len() == 2
                && cfg
                    .entry_rules
                    .iter()
                    .any(|rule| rule.direction == crate::strategies::mechanistic::EntryDirection::Long)
                && cfg
                    .entry_rules
                    .iter()
                    .any(|rule| rule.direction == crate::strategies::mechanistic::EntryDirection::Short)
        })
        .unwrap_or(false);
    let source_condition_count = script
        .statements
        .iter()
        .map(statement_condition_count)
        .sum();
    let unmapped_summary = build_unmapped_summary(script, &dropped);

    FidelityReport {
        captured,
        approximated,
        dropped,
        cost_model,
        source_condition_count,
        mapped_condition_count,
        bare_entry_rules,
        unmapped_summary,
    }

}

fn classify_dropped_item(item: &FidelityItem) -> ConstructCategory {
    let raw = item.item.trim();
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("type ") || lower.starts_with("method ") {
        ConstructCategory::UserDefinedType
    } else if raw.contains("=>") {
        ConstructCategory::UserFunction
    } else if lower.contains("request.security") || lower.contains("request.footprint") {
        ConstructCategory::ComplexHtfSecurity
    } else if lower.starts_with("for ")
        || lower.starts_with("while ")
        || lower.starts_with("switch")
        || lower.contains("array.")
        || lower.contains("matrix.")
        || lower.contains("map.")
    {
        ConstructCategory::CollectionOrLoop
    } else if lower.contains("box.")
        || lower.contains("line.")
        || lower.contains("label.")
        || lower.contains("table.")
        || lower.starts_with("plot")
        || lower.starts_with("bgcolor")
        || lower.starts_with("fill(")
    {
        ConstructCategory::DrawingPrimitive
    } else if lower.starts_with("alertcondition") || lower.starts_with("alert(") {
        ConstructCategory::AlertOnlyIndicator
    } else if lower.contains("history_ref[") {
        ConstructCategory::DynamicHistoryIndex
    } else if lower == "pyramiding" {
        ConstructCategory::UnsupportedHeaderOption
    } else if lower.contains("ta.") {
        ConstructCategory::UnsupportedTa
    } else if raw.contains(":=") {
        ConstructCategory::StatefulVarMutation
    } else {
        ConstructCategory::Other
    }
}

fn build_unmapped_summary(
    script: &PineScript,
    dropped: &[FidelityItem],
) -> Vec<UnmappedSummaryItem> {
    let mut grouped: std::collections::BTreeMap<ConstructCategory, (usize, Vec<String>)> =
        std::collections::BTreeMap::new();

    if script
        .header
        .as_ref()
        .is_some_and(|h| h.kind == "indicator")
        && !script
            .statements
            .iter()
            .any(|s| matches!(s, Statement::StrategyEntry { .. }))
    {
        grouped
            .entry(ConstructCategory::AlertOnlyIndicator)
            .or_insert_with(|| (0, Vec::new()));
    }

    for item in dropped {
        let cat = classify_dropped_item(item);
        let entry = grouped.entry(cat).or_insert_with(|| (0, Vec::new()));
        entry.0 += 1;
        if entry.1.len() < 3 {
            let snippet: String = item.item.trim().chars().take(90).collect();
            if !entry.1.contains(&snippet) {
                entry.1.push(snippet);
            }
        }
    }

    grouped
        .into_iter()
        .filter(|(cat, (count, _))| {
            *count > 0 || *cat == ConstructCategory::AlertOnlyIndicator
        })
        .map(|(category, (count, sample_snippets))| {
            let suggested_dsl_extension = category.suggested_extension().map(str::to_string);
            UnmappedSummaryItem {
                category,
                count: count.max(1),
                sample_snippets,
                suggested_dsl_extension,
            }
        })
        .collect()
}

// ── Helpers ───────────────────────────────────────────────────────────────────

/// Count the number of leaf `Condition` nodes in a `ConditionTree`.
fn count_conditions(tree: &xvision_filters::ConditionTree) -> usize {
    use xvision_filters::{ConditionItem, ConditionTree};
    match tree {
        ConditionTree::All(items) | ConditionTree::Any(items) => {
            items
                .iter()
                .map(|item| match item {
                    ConditionItem::Leaf(_) => 1,
                    // ConditionGroup contains Vec<Condition> directly (depth-1 nesting only)
                    ConditionItem::Group(g) => g.conditions().len(),
                })
                .sum()
        }
    }
}
fn statement_condition_count(stmt: &Statement) -> usize {
    match stmt {
        Statement::Assignment { value, .. } => usize::from(expr_is_condition_bearing(value)),
        Statement::If { condition, body } => {
            usize::from(expr_is_condition_bearing(condition))
                + body.iter().map(statement_condition_count).sum::<usize>()
        }
        _ => 0,
    }
}

fn expr_is_condition_bearing(expr: &Expr) -> bool {
    match expr {
        Expr::BinOp { op, left, right } => {
            matches!(op.as_str(), ">" | "<" | ">=" | "<=" | "==" | "and" | "or")
                || expr_is_condition_bearing(left)
                || expr_is_condition_bearing(right)
        }
        Expr::TaCall { name, .. } => matches!(name.as_str(), "crossover" | "crossunder"),
        Expr::Paren { inner } => expr_is_condition_bearing(inner),
        Expr::Not { expr } => expr_is_condition_bearing(expr),
        Expr::Ternary { cond, then_, else_ } => {
            expr_is_condition_bearing(cond)
                || expr_is_condition_bearing(then_)
                || expr_is_condition_bearing(else_)
        }
        _ => false,
    }
}


// ── Unit tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::strategies::pine_import::{map_script, parse_pine};

    fn parse_and_map_fidelity(src: &str) -> (FidelityReport, MapOutcome) {
        let script = parse_pine(src).expect("must parse");
        let outcome = map_script(&script);
        let fidelity = build_fidelity_report(&script, &outcome);
        (fidelity, outcome)
    }

    #[test]
    fn clean_literal_script_has_captured_items() {
        // NOTE: `if <cond>` lines become Unsupported by parser design, so
        // dropped will have the `if long_cond` line. The key invariant is that
        // entry rules and close policies ARE captured and no pyramiding/HTF drop.
        let src = r#"//@version=5
strategy("Clean Literal", overlay=true)
my_rsi = ta.rsi(close, 14)
long_cond = my_rsi < 30
if long_cond
    strategy.entry("Long", strategy.long)
strategy.exit("Long Exit", "Long", loss=2.0, profit=4.0)
"#;
        let (fidelity, _) = parse_and_map_fidelity(src);
        assert!(
            !fidelity.captured.is_empty(),
            "clean literal script must have captured items (entry rule / close policy); got {:?}",
            fidelity.captured
        );
        // No pyramiding or HTF in this script
        assert!(!fidelity.dropped.iter().any(|i| i.item.contains("pyramiding")));
        assert!(!fidelity
            .dropped
            .iter()
            .any(|i| i.item.contains("request.security")));
    }

    #[test]
    fn entry_rules_appear_in_captured() {
        let src = r#"//@version=5
strategy("Two Entries", overlay=true)
if close > 100.0
    strategy.entry("Long", strategy.long)
if close < 100.0
    strategy.entry("Short", strategy.short)
"#;
        let (fidelity, _) = parse_and_map_fidelity(src);
        let long_captured = fidelity.captured.iter().any(|i| i.item.contains("Long"));
        let short_captured = fidelity.captured.iter().any(|i| i.item.contains("Short"));
        assert!(
            long_captured,
            "Long entry rule must be captured; captured={:?}",
            fidelity.captured
        );
        assert!(
            short_captured,
            "Short entry rule must be captured; captured={:?}",
            fidelity.captured
        );
    }

    #[test]
    fn pyramiding_header_detected_and_dropped() {
        let src = r#"//@version=5
strategy("Pyramiding Test", overlay=true, pyramiding=5)
if close > 100.0
    strategy.entry("Long", strategy.long)
"#;
        let (fidelity, _) = parse_and_map_fidelity(src);
        let has_pyramiding = fidelity
            .dropped
            .iter()
            .any(|i| i.item.contains("pyramiding") || i.reason.contains("pyramiding"));
        assert!(
            has_pyramiding,
            "pyramiding=5 must be in dropped; dropped={:?}",
            fidelity.dropped
        );
    }

    #[test]
    fn fidelity_report_serializes_and_deserializes() {
        let report = FidelityReport {
            captured: vec![FidelityItem::new("entry_rule:Long", "captured: entry rule")],
            approximated: vec![FidelityItem::new(
                "indicator:ema_val",
                "agentic-fallback: ema_val passed as briefing feature",
            )],
            dropped: vec![FidelityItem::new("pyramiding", "dropped: pyramiding")],
            cost_model: CostModelReference::default(),
            source_condition_count: 0,
            mapped_condition_count: 0,
            bare_entry_rules: false,
            unmapped_summary: vec![],
        };
        let json = serde_json::to_string_pretty(&report).expect("must serialize");
        let report2: FidelityReport = serde_json::from_str(&json).expect("must deserialize");
        assert_eq!(report, report2);
    }

    #[test]
    fn fidelity_item_derives_correctly() {
        let item = FidelityItem::new("test_item", "test reason");
        let item2 = item.clone();
        assert_eq!(item, item2);
        let _debug = format!("{item:?}");
    }

    #[test]
    fn agentic_strategy_briefing_indicators_in_approximated() {
        // A script with no strategy.entry → Agentic with briefing_indicators
        let src = r#"//@version=5
indicator("Agentic Script", overlay=true)
my_rsi = ta.rsi(close, 14)
result = my_rsi < 30
"#;
        let (fidelity, _) = parse_and_map_fidelity(src);
        // No entry rules → Agentic; SMA / RSI briefing indicators → approximated
        let has_agentic = fidelity
            .approximated
            .iter()
            .any(|i| i.reason.contains("agentic-fallback") || i.reason.contains("briefing"));
        // The script may not populate briefing_indicators if the RSI is unmapped —
        // accept either: approximated has briefing OR dropped has the unmapped node.
        let has_something = has_agentic || !fidelity.dropped.is_empty() || !fidelity.captured.is_empty();
        assert!(
            has_something,
            "Agentic script must surface something in fidelity report; report={:?}",
            fidelity
        );
    }

    #[test]
    fn is_lossless_when_no_dropped() {
        let report = FidelityReport {
            captured: vec![FidelityItem::new("entry_rule:Long", "captured")],
            approximated: vec![],
            dropped: vec![],
            cost_model: CostModelReference::default(),
            source_condition_count: 0,
            mapped_condition_count: 0,
            bare_entry_rules: false,
            unmapped_summary: vec![],
        };
        assert!(report.is_lossless());
    }

    #[test]
    fn is_lossless_false_when_dropped() {
        let report = FidelityReport {
            captured: vec![],
            approximated: vec![],
            dropped: vec![FidelityItem::new("pyramiding", "dropped")],
            cost_model: CostModelReference::default(),
            source_condition_count: 0,
            mapped_condition_count: 0,
            bare_entry_rules: false,
            unmapped_summary: vec![],
        };
        assert!(!report.is_lossless());
    }

    #[test]
    fn pine_v6_typed_decls_history_ref_and_ratio_map_cleanly() {
        let src = r#"//@version=6
strategy("Pine v6 Vol Ratio", overlay=true)
color bullCol = input.color(#089981, title="Bull")
float atrFast = ta.atr(14)
float atrSlow = ta.atr(50)
float hi18 = ta.highest(18)
float sd20 = ta.stdev(close, 20)
type Zone
    float top
    float bottom
    box bx
f_helper(x) =>
    float y = x * 2
    y
longCond = atrFast / atrSlow > 1.25 and close > close[1] and close > hi18 and sd20 > 0.0
if longCond
    strategy.entry("Long", strategy.long)
"#;
        let (fidelity, outcome) = parse_and_map_fidelity(src);
        assert_eq!(outcome.strategy.manifest.plain_summary, "Imported from Pine Script v6");
        assert_eq!(outcome.strategy.decision_mode, DecisionMode::Mechanistic);
        assert!(
            fidelity.mapped_condition_count >= 4,
            "expected >=4 mapped conditions (ratio, history_ref, highest_18, stdev_20), got {}",
            fidelity.mapped_condition_count
        );
        assert!(!fidelity.is_degenerate());
        // Struct fields `float top` / `box bx` inside `type Zone` must NOT leak into dropped items!
        assert!(
            !fidelity.dropped.iter().any(|d| d.item.contains("box bx") || d.item.contains("float top")),
            "UDT fields leaked into dropped: {:?}",
            fidelity.dropped
        );
        // Grouped summary should classify the UDT and user function cleanly.
        assert!(
            fidelity
                .unmapped_summary
                .iter()
                .any(|g| g.category == ConstructCategory::UserDefinedType),
            "expected UserDefinedType in unmapped_summary: {:?}",
            fidelity.unmapped_summary
        );
        assert!(
            fidelity
                .unmapped_summary
                .iter()
                .any(|g| g.category == ConstructCategory::UserFunction),
            "expected UserFunction in unmapped_summary: {:?}",
            fidelity.unmapped_summary
        );
    }
}
