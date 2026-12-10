# `qtmath` Offline Portfolio Shrinkage & Causal HMM Benchmark (Train -> 2024 Val Only)

- **LLM Calls:** `0` | **2025 Sealed Test Touched:** `False`
- **Train Window (Fit):** `2022-06-15 .. 2023-12-31` (`3383` aligned bars, `3389` BTC 4h return bars)
- **Val Window (OOS Eval):** `2024-01-03 .. 2024-12-31` (`2177` aligned bars, `2183` BTC 4h return bars)

## 1. Ledoit-Wolf Shrinkage vs. Static Equal-Weight Blend (`qtmath.level03_linear_algebra`)

- **Train Shrinkage Intensity (`delta`):** `0.0351`
- **Matrix Condition Number (`kappa`):** Sample `11.55` -> Ledoit-Wolf `10.12`
- **Frozen Train Weights (Long-Only Min-Var):** `{"trend": 0.160589, "expansion": 0.015303, "chop": 0.265161, "crash": 0.558946}`
- **Frozen Train Weights (Unconstrained Min-Var):** `{"trend": 0.160589, "expansion": 0.015303, "chop": 0.265161, "crash": 0.558946}`

| Allocation (Fit on Train, 1.0% Sizing) | 2024 Val Ret% | 2024 Val Sharpe | 2024 Val Max DD% | 2024 Val Ann Vol |
|---|---:|---:|---:|---:|
| Static Equal-Weight Blend | 7.04% | 1.45 | 3.02% | 4.79% |
| Ledoit-Wolf Min-Var (Long-Only) | 4.94% | 1.42 | 3.02% | 3.45% |
| Ledoit-Wolf Min-Var (Unconstrained) | 4.94% | 1.42 | 3.02% | 3.45% |

## 2. Causal 3-State Gaussian HMM vs. Rule-Based `regime_router.rs` (`qtmath.level10_research_ml`)

- **Train EM Log-Likelihood:** `11689.97` (strictly causal forward filter `hmm_filter` on `2024 Val`, never Viterbi/smoothed)

| State | Label | Train Mean (4h) | Train Std (4h) | Train Ann Vol | Self-Trans `P_ii` | Expected Duration (Bars) | Train Stationary % | Val Filtered % |
|---:|---|---:|---:|---:|---:|---:|---:|---:|
| 0 | `low_vol` | 0.000008 | 0.002513 | 11.8% | 0.7583 | 4.1 | 39.1% | 27.1% |
| 1 | `mid_vol` | 0.000009 | 0.008799 | 41.2% | 0.7682 | 4.3 | 49.0% | 62.4% |
| 2 | `high_vol_crash` | 0.001611 | 0.023388 | 109.5% | 0.7541 | 4.1 | 11.9% | 10.6% |

### Regime Stability & Whipsaw Comparison (`2024 Val`)

| Detector | Total Transitions | Avg Dwell (Bars) | Crash-State Transitions | Crash Avg Dwell (Bars) | Val Crash % |
|---|---:|---:|---:|---:|---:|
| Causal 3-State HMM (`hmm_filter`) | 671 | 3.2 | 205 | 10.6 | 10.56% |
| Rule-Based `regime_router.rs` | 294 | 7.4 | 109 | 19.8 | 29.81% |

- **Crash Agreement (`hmm_filter` vs `regime_router`):** `70.65%` | `E[P(crash) | router=crash] = 0.2376` vs `E[P(crash) | router!=crash] = 0.1165`

### Out-of-Sample `2024 Val` Portfolio Comparison (1.0% Sizing)

| Regime / Allocation Method | 2024 Val Ret% | 2024 Val Sharpe | 2024 Val Max DD% |
|---|---:|---:|---:|
| Static Equal-Weight Blend (Baseline) | 7.04% | 1.45 | 3.02% |
| Causal HMM Defensive Tilt (`p_crash` -> `crash`) | 6.24% | 1.13 | 3.17% |
| Rule-Based `regime_router` (`hold_existing`) | 2.95% | 0.42 | 10.14% |
| Rule-Based `regime_router` (`gradual_rebalance`) | 4.36% | 0.73 | 5.33% |
