---
name: quant-trading-math
description: The math behind quant trading bots, 10 levels and 50 formulas, with tested Python functions. Use when building, checking or explaining a trading system (sizing, risk, backtest statistics, option pricing, execution costs, regime detection), or when tutoring someone for a quant interview.
---

> **Xvision Scope Note:** Xvision's Rust `xvn_*` tools remain the source of truth for OHLCV indicators, execution simulation, and backtests.
> Use `qtmath` strictly for statistical significance, portfolio risk/shrinkage, and research-bias calculations (with per-period Sharpe ratios and raw kurtosis = 3.0 for normal).

# Quant trading math

Repo: https://github.com/51bodila/quant-trading-math · Python package `qtmath` (numpy + scipy only).

## When you work on a trading system

1. Never do the arithmetic in your head. Import the function from `qtmath` and run it.
2. Pick the level that matches the question:

| Question | Level | Module |
|---|---|---|
| Odds, expectation, distributions | 1 probability | `qtmath.level01_probability` |
| Is the edge real? Sharpe t-stat, regression, multiple testing | 2 statistics | `qtmath.level02_statistics` |
| Covariance, portfolio variance, PCA | 3 linear algebra | `qtmath.level03_linear_algebra` |
| Optimisation, mean-variance, Lagrange | 4 calculus and optimization | `qtmath.level04_calculus_optimization` |
| Autocorrelation, AR, GARCH, stationarity | 5 time series | `qtmath.level05_time_series` |
| Brownian motion, GBM, Ito | 6 stochastic calculus | `qtmath.level06_stochastic_calculus` |
| Black-Scholes, Greeks, put-call parity | 7 derivatives | `qtmath.level07_derivatives` |
| Kelly, VaR, drawdown, risk parity | 8 portfolio and risk | `qtmath.level08_portfolio_risk` |
| Spread, impact, order flow, execution | 9 microstructure and execution | `qtmath.level09_microstructure` |
| Overfitting, cross-validation, regimes | 10 research and ML | `qtmath.level10_research_ml` |

3. Read the level page in `levels/NN-*/README.md` for the meaning, where it makes money and the interview angle.
4. Report every number with the function that produced it.

## When you tutor

Use `data/tutor-prompt.txt`: ask the person's target role, teach one level at a time, ask each formula's interview question and wait for the answer, then grade it with the worked steps.

## Rules

- Educational, not financial advice. Paper-trade before anything is live.
- If a number on the sheet looks wrong, say so and show the working.
