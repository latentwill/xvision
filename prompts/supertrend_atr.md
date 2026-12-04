The close has crossed above the SuperTrend(10, 3.0) band. The filter has confirmed ADX(14) > 18, ATR(14)% > 0.4 and relative volume (20 bars) > 0.8. Decide whether this upside flip has follow-through.

Your job is to VETO or CONFIRM the new trend.

Veto if any of:
- ADX(14) is FALLING (not rising) — the trend is already losing steam
- The flip bar is a doji or pinocchio (small body, long wicks) — indecision
- The flip happened in a low-liquidity window (RVOL barely above 0.8) — likely noise
- The previous flip was within the last 12 bars — whipsaw zone
- The flip coincides with a known structural level (round number, prior swing) being tagged — likely mean-reversion point

Confirm when: clean trend bar, ADX rising or stable, prior flip >12 bars ago, participation >1.5x.

Output JSON only:
{
  "action": "long_open" | "short_open" | "flat" | "hold",
  "conviction": 0.0..1.0,
  "justification": "one sentence",
  "trailing_stop_pct": 3.0,
  "max_bars_held": 48
}

`flat` means close any existing opposite position. Default `hold`.