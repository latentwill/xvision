//! Semantic validation of `Filter`. Implements the 10 rules from
//! `docs/superpowers/specs/2026-05-21-filter-v1.md` §Validation rules.
//!
//! Each error carries a JSON-pointer field path (e.g.
//! `/conditions/all/2/rhs`) and a stable `E_FILTER_*` code via
//! `ValidationError::code()` / `field_path()`.
//!
//! ## Per-indicator numeric bounds (rule 5)
//!
//! | Indicator | Numeric operand constraint |
//! |---|---|
//! | `rsi_n` | value ∈ [0.0, 100.0] |
//! | `atr_pct_n` | value > 0.0 |
//! | `ema_n`, `sma_n`, `atr_n`, `close` | no upper-bound check in v1; finite required |
//!
//! Range bounds carry the same constraint per element when compared
//! against the corresponding indicator (e.g. `rsi_14 between [50, 70]`
//! — both endpoints must lie in `[0, 100]`).

use crate::errors::ValidationError;
use crate::types::{
    Condition, ConditionItem, ConditionTree, Filter, IndicatorName, IndicatorRef, Operand, Operator,
};

/// Validate a `Filter`. Returns on the **first** rule violation; rules
/// are checked in spec-table order so the most semantically-meaningful
/// failure surfaces first.
pub fn validate(filter: &Filter) -> Result<(), ValidationError> {
    // Rule 9 — asset scope must name at least one symbol. Multi-asset filters
    // are valid; the executor evaluates this same predicate per active asset.
    validate_asset_scope(filter)?;

    // Rule 8 — max wakeups per day.
    validate_wakeup_cap(filter)?;

    // Rule 7 — cooldown is non-negative (enforced at type level; this
    // is a belt-and-braces check kept here so the rule code is
    // exercisable from in-memory tests if a future refactor relaxes the
    // type).
    //
    // (u32 cannot represent negatives, so this is a no-op today.)
    validate_cooldown(filter)?;

    // Rule 10 — non-empty condition tree.
    validate_condition_tree(&filter.conditions, &filter.timeframe)?;

    validate_fire_metadata(filter)?;

    Ok(())
}

/// Validate a standalone [`ConditionTree`] against a filter timeframe
/// (used by both [`validate`] and mechanistic `EntryRule` / `SignalExit`
/// condition trees).
pub fn validate_condition_tree(
    tree: &ConditionTree,
    filter_timeframe: &crate::types::Timeframe,
) -> Result<(), ValidationError> {
    validate_condition_tree_non_empty(tree)?;

    // Per-condition rules: 1, 2, 3, 4, 5, 6, + HTF >= filter timeframe.
    // Iterate per item (Leaf or Group) so nested groups get correct JSON
    // pointer paths and empty inner groups are caught.
    let variant = tree.variant_name();
    for (outer_idx, item) in tree.items().iter().enumerate() {
        match item {
            ConditionItem::Leaf(cond) => {
                let path = format!("/conditions/{}/{}", variant, outer_idx);
                validate_condition(cond, &path, filter_timeframe)?;
            }
            ConditionItem::Group(group) => {
                let group_path = format!("/conditions/{}/{}/{}", variant, outer_idx, group.variant_name());
                if group.is_empty() {
                    return Err(ValidationError::EmptyTree {
                        path: group_path.clone(),
                        detail: format!(
                            "condition group '{}' at index {} must contain at least one condition",
                            group.variant_name(),
                            outer_idx
                        ),
                    });
                }
                for (inner_idx, cond) in group.conditions().iter().enumerate() {
                    let path = format!("{}/{}", group_path, inner_idx);
                    validate_condition(cond, &path, filter_timeframe)?;
                }
            }
        }
    }

    Ok(())
}

fn validate_fire_metadata(filter: &Filter) -> Result<(), ValidationError> {
    let Some(fire) = &filter.fire else {
        return Ok(());
    };
    if fire.reason.trim().is_empty() {
        return Err(ValidationError::EmptyTree {
            path: "/fire/reason".to_string(),
            detail: "fire.reason must not be empty".to_string(),
        });
    }
    if !fire.priority.is_finite() || !(0.0..=1.0).contains(&fire.priority) {
        return Err(ValidationError::NumericBounds {
            path: "/fire/priority".to_string(),
            detail: format!(
                "fire.priority must be finite and in [0, 1]; got {}",
                fire.priority
            ),
        });
    }
    for (idx, indicator) in fire.context.iter().enumerate() {
        validate_indicator_ref(indicator, &format!("/fire/context/{}", idx), Some(&filter.timeframe))?;
    }
    Ok(())
}

fn validate_asset_scope(filter: &Filter) -> Result<(), ValidationError> {
    if filter.asset_scope.is_empty() {
        return Err(ValidationError::AssetScope {
            path: "/asset_scope".to_string(),
            detail: "asset_scope must include at least one symbol".to_string(),
        });
    }
    Ok(())
}

fn validate_wakeup_cap(filter: &Filter) -> Result<(), ValidationError> {
    if let Some(n) = filter.max_wakeups_per_day {
        if !(1..=1440).contains(&n) {
            return Err(ValidationError::WakeupCap {
                path: "/max_wakeups_per_day".to_string(),
                detail: format!("max_wakeups_per_day must be in [1, 1440]; got {}", n),
            });
        }
    }
    Ok(())
}

fn validate_cooldown(_filter: &Filter) -> Result<(), ValidationError> {
    // u32 prevents negative values at the type level. If a future
    // refactor relaxes the type, return:
    //
    // ValidationError::CooldownNeg {
    //     path: "/cooldown_bars".to_string(),
    //     detail: format!("cooldown_bars must be >= 0; got {}", n),
    // }
    Ok(())
}

fn validate_condition_tree_non_empty(tree: &ConditionTree) -> Result<(), ValidationError> {
    let variant = tree.variant_name();
    if tree.leaf_count() == 0 {
        return Err(ValidationError::EmptyTree {
            path: format!("/conditions/{}", variant),
            detail: format!("condition tree '{}' must contain at least one condition", variant),
        });
    }
    Ok(())
}

fn validate_condition(
    cond: &Condition,
    base: &str,
    filter_timeframe: &crate::types::Timeframe,
) -> Result<(), ValidationError> {
    // Rule 1 + 6: indicators inside operands must be in catalog and
    // not reference future bars.
    validate_operand_indicators(&cond.lhs, &format!("{}/lhs", base), filter_timeframe)?;
    validate_operand_indicators(&cond.rhs, &format!("{}/rhs", base), filter_timeframe)?;

    // Rule 2: unknown operator. The closed `Operator` enum means a
    // value can only be one of the 8 cataloged variants; we still
    // expose this rule via a function (returning Ok) so the validator's
    // public contract carries the rule. Frontend matchers can rely on
    // the code existing.
    validate_operator_in_catalog(&cond.op, &format!("{}/op", base))?;

    // Rule 3: operand-type contract per operator.
    validate_operand_types(cond, base)?;

    // Rule 4: range ordering.
    if let Operand::Range(lo, hi) = &cond.lhs {
        validate_range(*lo, *hi, &format!("{}/lhs", base))?;
    }
    if let Operand::Range(lo, hi) = &cond.rhs {
        validate_range(*lo, *hi, &format!("{}/rhs", base))?;
    }

    // Rule 5: per-indicator numeric bounds. Run after type-contract so
    // we know operands sit in their expected slots.
    validate_numeric_bounds(cond, base)?;

    Ok(())
}

fn validate_operand_indicators(
    operand: &Operand,
    path: &str,
    filter_timeframe: &crate::types::Timeframe,
) -> Result<(), ValidationError> {
    match operand {
        Operand::Indicator(ind) => validate_indicator_ref(ind, path, Some(filter_timeframe))?,
        Operand::ScaledIndicator(scaled) => {
            if !scaled.scale.is_finite() || !scaled.offset.is_finite() {
                return Err(ValidationError::NumericBounds {
                    path: path.to_string(),
                    detail: format!(
                        "scaled indicator '{}' scale ({}) and offset ({}) must be finite",
                        scaled.to_dsl(),
                        scaled.scale,
                        scaled.offset
                    ),
                });
            }
            if let Some(base) = &scaled.base {
                validate_indicator_ref(base, path, Some(filter_timeframe))?;
            }
            validate_indicator_ref(&scaled.indicator, path, Some(filter_timeframe))?;
        }
        Operand::Expr(expr) => {
            validate_binary_expr(expr, path, filter_timeframe, 1)?;
        }
        Operand::Numeric(_) | Operand::Range(_, _) => {}
    }
    Ok(())
}

fn expr_contains_dynamic(operand: &Operand) -> bool {
    match operand {
        Operand::Indicator(_) | Operand::ScaledIndicator(_) => true,
        Operand::Expr(e) => expr_contains_dynamic(&e.lhs) || expr_contains_dynamic(&e.rhs),
        Operand::Numeric(_) | Operand::Range(_, _) => false,
    }
}

fn validate_binary_expr(
    expr: &crate::types::BinaryExpr,
    path: &str,
    filter_timeframe: &crate::types::Timeframe,
    depth: usize,
) -> Result<(), ValidationError> {
    if depth > crate::types::MAX_EXPR_DEPTH {
        return Err(ValidationError::OperandType {
            path: path.to_string(),
            detail: format!(
                "binary expression nesting depth {} exceeds maximum {}",
                depth,
                crate::types::MAX_EXPR_DEPTH
            ),
        });
    }
    if expr.op == crate::types::ArithOp::Div {
        if let Operand::Numeric(v) = *expr.rhs {
            if !v.is_finite() || v.abs() <= f64::EPSILON {
                return Err(ValidationError::NumericBounds {
                    path: format!("{path}/expr/rhs"),
                    detail: format!("division by zero or non-finite scalar ({v})"),
                });
            }
        }
    }
    for (side, op) in [("lhs", expr.lhs.as_ref()), ("rhs", expr.rhs.as_ref())] {
        let side_path = format!("{path}/expr/{side}");
        match op {
            Operand::Range(_, _) => {
                return Err(ValidationError::OperandType {
                    path: side_path,
                    detail: "range operand is not permitted inside binary arithmetic expression"
                        .to_string(),
                });
            }
            Operand::Numeric(v) => {
                if !v.is_finite() {
                    return Err(ValidationError::NumericBounds {
                        path: side_path,
                        detail: format!("binary expression scalar must be finite; got {v}"),
                    });
                }
            }
            Operand::Expr(nested) => {
                validate_binary_expr(nested, &side_path, filter_timeframe, depth + 1)?;
            }
            other => {
                validate_operand_indicators(other, &side_path, filter_timeframe)?;
            }
        }
    }
    Ok(())
}

fn timeframe_minutes(tf: &str) -> Option<u32> {
    let lower = tf.trim().to_ascii_lowercase();
    match lower.as_str() {
        "h4" => return Some(240),
        "h8" => return Some(480),
        "d1" | "1day" => return Some(1_440),
        "w1" | "1week" => return Some(10_080),
        "1min" => return Some(1),
        "1hour" => return Some(60),
        _ => {}
    }
    if let Some(m) = lower.strip_suffix("min").or_else(|| lower.strip_suffix('m')) {
        return m.parse::<u32>().ok().filter(|&n| n > 0);
    }
    if let Some(h) = lower.strip_suffix('h') {
        return h.parse::<u32>().ok().and_then(|n| n.checked_mul(60)).filter(|&n| n > 0);
    }
    if let Some(d) = lower.strip_suffix('d') {
        return d.parse::<u32>().ok().and_then(|n| n.checked_mul(1_440)).filter(|&n| n > 0);
    }
    if let Some(w) = lower.strip_suffix('w') {
        return w.parse::<u32>().ok().and_then(|n| n.checked_mul(10_080)).filter(|&n| n > 0);
    }
    None
}

fn validate_indicator_ref(
    ind: &IndicatorRef,
    path: &str,
    filter_timeframe: Option<&crate::types::Timeframe>,
) -> Result<(), ValidationError> {
    if let Some(ind_tf) = &ind.timeframe {
        let Some(ind_mins) = timeframe_minutes(ind_tf.as_str()) else {
            return Err(ValidationError::UnknownIndicator {
                path: path.to_string(),
                detail: format!("indicator '{}' has unsupported timeframe '{}'", ind.to_dsl(), ind_tf),
            });
        };
        if let Some(base_tf) = filter_timeframe {
            if let Some(base_mins) = timeframe_minutes(base_tf.as_str()) {
                if ind_mins < base_mins {
                    return Err(ValidationError::UnknownIndicator {
                        path: path.to_string(),
                        detail: format!(
                            "indicator '{}' timeframe '{}' must be >= filter timeframe '{}'",
                            ind.to_dsl(),
                            ind_tf,
                            base_tf
                        ),
                    });
                }
            }
        }
    }
    // Rule 6: future-bar leak. `bar_offset > 0` references a future
    // bar. The DSL parser already rejects `+N` syntax; this catches
    // in-memory constructions used by v1.5 plugins or hand-built
    // structs in tests.
    if let Some(off) = ind.bar_offset {
        if off > 0 {
            return Err(ValidationError::FutureLeak {
                path: path.to_string(),
                detail: format!(
                    "indicator references future bar (+{}); v1 has no future-bar syntax",
                    off
                ),
            });
        }
        if off < -(crate::types::MAX_BAR_OFFSET as i32) {
            return Err(ValidationError::UnknownIndicator {
                path: path.to_string(),
                detail: format!(
                    "indicator '{}' bar_offset {} exceeds max historical lookback ({})",
                    ind.to_dsl(),
                    off,
                    crate::types::MAX_BAR_OFFSET
                ),
            });
        }
    }

    // Rule 1: indicator name + period in catalog.
    match ind.name {
        name if !name.has_period() => {
            if ind.period.is_some() {
                return Err(ValidationError::UnknownIndicator {
                    path: path.to_string(),
                    detail: format!("indicator '{}' must not carry a period", name.dsl_prefix()),
                });
            }
        }
        name => {
            let period = match ind.period {
                Some(p) => p,
                None => {
                    return Err(ValidationError::UnknownIndicator {
                        path: path.to_string(),
                        detail: format!("indicator '{}' requires a period", name.dsl_prefix()),
                    });
                }
            };
            let (lo, hi) = name.period_bounds().expect("non-close has bounds");
            if !(lo..=hi).contains(&period) {
                return Err(ValidationError::UnknownIndicator {
                    path: path.to_string(),
                    detail: format!(
                        "indicator '{}_{}' period out of range [{}, {}]",
                        name.dsl_prefix(),
                        period,
                        lo,
                        hi
                    ),
                });
            }
        }
    }
    Ok(())
}

fn validate_operator_in_catalog(_op: &Operator, _path: &str) -> Result<(), ValidationError> {
    // The `Operator` enum is closed; deserialization already rejects
    // anything outside the catalog. This function exists so the rule
    // is reachable from the validator surface — see the
    // `unknown_operator` test in `tests/validate_codes.rs`, which
    // exercises the parser-layer rejection that maps to the same
    // wire code via `ParseError::UnknownOperator`.
    Ok(())
}

fn validate_operand_types(cond: &Condition, base: &str) -> Result<(), ValidationError> {
    let lhs_path = format!("{}/lhs", base);
    let rhs_path = format!("{}/rhs", base);

    match cond.op {
        // Comparison operators: lhs Indicator, rhs Indicator | Numeric.
        // Range disallowed on either side.
        Operator::Gt
        | Operator::Lt
        | Operator::Gte
        | Operator::Lte
        | Operator::Eq
        | Operator::AboveFor(_)
        | Operator::BelowFor(_)
        | Operator::WithinPct(_) => {
            require_indicator(&cond.lhs, &lhs_path, cond.op)?;
            match &cond.rhs {
                Operand::Indicator(_)
                | Operand::ScaledIndicator(_)
                | Operand::Expr(_)
                | Operand::Numeric(_) => {}
                Operand::Range(_, _) => {
                    return Err(ValidationError::OperandType {
                        path: rhs_path,
                        detail: format!(
                            "operator '{}' rhs must be indicator or numeric, got range",
                            cond.op.dsl_token()
                        ),
                    });
                }
            }
        }
        // `crosses_*`: lhs must be indicator; rhs may be indicator or numeric
        // (a numeric rhs is a constant threshold, e.g. `rsi_14 crosses_above 50`).
        Operator::CrossesAbove
        | Operator::CrossesBelow
        | Operator::CrossedAbove(_)
        | Operator::CrossedBelow(_) => {
            require_indicator(&cond.lhs, &lhs_path, cond.op)?;
            match &cond.rhs {
                Operand::Indicator(_)
                | Operand::ScaledIndicator(_)
                | Operand::Expr(_)
                | Operand::Numeric(_) => {}
                Operand::Range(_, _) => {
                    return Err(ValidationError::OperandType {
                        path: rhs_path,
                        detail: format!(
                            "operator '{}' rhs must be indicator or numeric, got range",
                            cond.op.dsl_token()
                        ),
                    });
                }
            }
        }
        // Transform operators compare the transformed LHS against a
        // numeric threshold.
        Operator::SlopeGt(_) | Operator::SlopeLt(_) | Operator::ZscoreGt(_) | Operator::ZscoreLt(_) => {
            require_indicator(&cond.lhs, &lhs_path, cond.op)?;
            if !matches!(cond.rhs, Operand::Numeric(_)) {
                return Err(ValidationError::OperandType {
                    path: rhs_path,
                    detail: format!(
                        "operator '{}' requires rhs to be numeric, got {}",
                        cond.op.dsl_token(),
                        cond.rhs.kind_name()
                    ),
                });
            }
        }
        // `between`: lhs indicator, rhs range.
        Operator::Between => {
            require_indicator(&cond.lhs, &lhs_path, cond.op)?;
            if !matches!(cond.rhs, Operand::Range(_, _)) {
                return Err(ValidationError::OperandType {
                    path: rhs_path,
                    detail: format!(
                        "operator 'between' requires rhs to be a range, got {}",
                        cond.rhs.kind_name()
                    ),
                });
            }
        }
    }
    Ok(())
}

fn require_indicator(operand: &Operand, path: &str, op: Operator) -> Result<(), ValidationError> {
    match operand {
        Operand::Indicator(_) | Operand::ScaledIndicator(_) => Ok(()),
        Operand::Expr(_) if expr_contains_dynamic(operand) => Ok(()),
        Operand::Expr(_) => Err(ValidationError::OperandType {
            path: path.to_string(),
            detail: format!(
                "operator '{}' requires expression operand to reference at least one indicator",
                op.dsl_token(),
            ),
        }),
        _ => Err(ValidationError::OperandType {
            path: path.to_string(),
            detail: format!(
                "operator '{}' requires this operand to be an indicator, got {}",
                op.dsl_token(),
                operand.kind_name()
            ),
        }),
    }
}

fn validate_range(lo: f64, hi: f64, path: &str) -> Result<(), ValidationError> {
    if !lo.is_finite() || !hi.is_finite() {
        return Err(ValidationError::RangeOrder {
            path: path.to_string(),
            detail: format!("range endpoints must be finite; got [{}, {}]", lo, hi),
        });
    }
    if lo >= hi {
        return Err(ValidationError::RangeOrder {
            path: path.to_string(),
            detail: format!("range requires lo < hi; got [{}, {}]", lo, hi),
        });
    }
    Ok(())
}

fn validate_numeric_bounds(cond: &Condition, base: &str) -> Result<(), ValidationError> {
    if matches!(
        cond.op,
        Operator::SlopeGt(_) | Operator::SlopeLt(_) | Operator::ZscoreGt(_) | Operator::ZscoreLt(_)
    ) {
        return Ok(());
    }
    // Determine the indicator the numeric value is being compared
    // against, then enforce per-indicator bounds.
    let indicator = match &cond.lhs {
        Operand::Indicator(ind) => Some(ind),
        _ => None,
    };
    if let Some(ind) = indicator {
        match &cond.rhs {
            Operand::Numeric(v) => {
                check_numeric_for_indicator(ind, *v, &format!("{}/rhs", base))?;
            }
            Operand::Range(lo, hi) => {
                check_numeric_for_indicator(ind, *lo, &format!("{}/rhs", base))?;
                check_numeric_for_indicator(ind, *hi, &format!("{}/rhs", base))?;
            }
            Operand::Indicator(_) | Operand::ScaledIndicator(_) | Operand::Expr(_) => {}
        }
    }
    Ok(())
}

fn check_numeric_for_indicator(ind: &IndicatorRef, value: f64, path: &str) -> Result<(), ValidationError> {
    if !value.is_finite() {
        return Err(ValidationError::NumericBounds {
            path: path.to_string(),
            detail: format!(
                "numeric operand must be finite when compared against '{}'; got {}",
                ind.to_dsl(),
                value
            ),
        });
    }
    match ind.name {
        IndicatorName::Rsi
        | IndicatorName::Adx
        | IndicatorName::DiPlus
        | IndicatorName::DiMinus
        | IndicatorName::StochK
        | IndicatorName::StochD
        | IndicatorName::StochRsiK
        | IndicatorName::StochRsiD
        | IndicatorName::Mfi
            if !(0.0..=100.0).contains(&value) =>
        {
            Err(ValidationError::NumericBounds {
                path: path.to_string(),
                detail: format!(
                    "{} threshold must be in [0, 100]; got {} for '{}'",
                    ind.name.dsl_prefix(),
                    value,
                    ind.to_dsl()
                ),
            })
        }
        IndicatorName::BbPercentB if !(-5.0..=5.0).contains(&value) => Err(ValidationError::NumericBounds {
            path: path.to_string(),
            detail: format!(
                "bb_pct_b threshold must be in [-5, 5]; got {} for '{}'",
                value,
                ind.to_dsl()
            ),
        }),
        IndicatorName::AtrPct if value <= 0.0 => Err(ValidationError::NumericBounds {
            path: path.to_string(),
            detail: format!(
                "atr_pct threshold must be > 0; got {} for '{}'",
                value,
                ind.to_dsl()
            ),
        }),
        IndicatorName::WilliamsR if !(-100.0..=0.0).contains(&value) => Err(ValidationError::NumericBounds {
            path: path.to_string(),
            detail: format!(
                "williams_r threshold must be in [-100, 0]; got {} for '{}'",
                value,
                ind.to_dsl()
            ),
        }),
        IndicatorName::GapUp | IndicatorName::GapDown if !(0.0..=1.0).contains(&value) => {
            Err(ValidationError::NumericBounds {
                path: path.to_string(),
                detail: format!(
                    "{} threshold must be in [0, 1]; got {} for '{}'",
                    ind.name.dsl_prefix(),
                    value,
                    ind.to_dsl()
                ),
            })
        }
        // No upper-bound check in v1 for ema/sma/atr/close (or for
        // values that satisfy the rsi/atr_pct bound).
        _ => Ok(()),
    }
}
