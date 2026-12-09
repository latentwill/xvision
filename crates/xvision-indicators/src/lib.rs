//! Shared incremental and batch technical indicator math.
//!
//! All indicator engines across `xvision-filters`, `xvision-data`, and
//! `xvision-engine` delegate to these implementations so filters, LLM
//! briefings, chart panels, and SL/TP sizing compute identical numbers.
//!
//! Numerical contracts:
//! * **SMA** — trailing arithmetic mean of the last `period` values.
//! * **EMA** — canonical SMA-seeded EMA: collects the first `period` values,
//!   seeds with their arithmetic mean on bar `period - 1` (0-indexed), then
//!   updates `ema[t] = alpha * x[t] + (1 - alpha) * ema[t-1]` where
//!   `alpha = 2 / (period + 1)`. Returns `None` during warmup.
//! * **RSI (Wilder RMA)** — collects the first `period` deltas (so
//!   `period + 1` closes), seeds with simple averages of gains/losses, then
//!   updates `(avg * (period - 1) + val) / period`. Constant series yields
//!   `50.0`; monotone-up series yields `100.0`.
//! * **ATR (Wilder RMA)** — computes true range from `(high, low, prev_close)`
//!   starting at bar 1, seeds with the simple mean of the first `period` TRs,
//!   then updates `(prev * (period - 1) + tr) / period`.
//! * **Bollinger** — SMA middle band with population standard deviation
//!   (divisor `period`).
//! * **MACD** — fast/slow/signal SMA-seeded EMAs; signal EMA is fed only once
//!   both fast and slow EMAs are warm.
//! * **Donchian** — rolling `period` high/low window with both pre-push
//!   breakout snapshot (`upper`/`lower`) and inclusive snapshot
//!   (`current_upper`/`current_lower`).

use std::collections::VecDeque;

/// True range given current bar `high`, `low`, and prior bar's `prev_close`.
#[inline]
pub fn true_range(high: f64, low: f64, prev_close: f64) -> f64 {
    let a = high - low;
    let b = (high - prev_close).abs();
    let c = (low - prev_close).abs();
    a.max(b).max(c)
}

/// Rolling fixed-size window supporting mean, population stddev, min, max, and WMA.
#[derive(Debug, Clone)]
pub struct WindowState {
    period: usize,
    window: VecDeque<f64>,
    sum: f64,
}

impl WindowState {
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "period must be > 0");
        Self {
            period,
            window: VecDeque::with_capacity(period),
            sum: 0.0,
        }
    }

    pub fn period(&self) -> usize {
        self.period
    }

    pub fn len(&self) -> usize {
        self.window.len()
    }

    pub fn is_empty(&self) -> bool {
        self.window.is_empty()
    }

    pub fn values(&self) -> impl Iterator<Item = f64> + '_ {
        self.window.iter().copied()
    }

    pub fn push(&mut self, value: f64) {
        self.window.push_back(value);
        self.sum += value;
        if self.window.len() > self.period {
            self.sum -= self.window.pop_front().expect("window non-empty");
        }
    }

    pub fn is_full(&self) -> bool {
        self.window.len() == self.period
    }

    pub fn mean(&self) -> Option<f64> {
        self.is_full().then_some(self.sum / self.period as f64)
    }

    /// Population standard deviation (divisor `period`, matching TA-Lib).
    pub fn stddev(&self) -> Option<f64> {
        let mean = self.mean()?;
        let var = self
            .window
            .iter()
            .map(|v| {
                let d = *v - mean;
                d * d
            })
            .sum::<f64>()
            / self.period as f64;
        Some(var.sqrt())
    }

    pub fn min(&self) -> Option<f64> {
        self.is_full()
            .then(|| self.window.iter().fold(f64::INFINITY, |a, b| a.min(*b)))
    }

    pub fn max(&self) -> Option<f64> {
        self.is_full()
            .then(|| self.window.iter().fold(f64::NEG_INFINITY, |a, b| a.max(*b)))
    }

    pub fn wma(&self) -> Option<f64> {
        if !self.is_full() {
            return None;
        }
        let (weighted, denom) =
            self.window
                .iter()
                .enumerate()
                .fold((0.0, 0.0), |(sum, weight_sum), (idx, value)| {
                    let weight = (idx + 1) as f64;
                    (sum + *value * weight, weight_sum + weight)
                });
        Some(weighted / denom)
    }
}

/// Incremental Simple Moving Average.
#[derive(Debug, Clone)]
pub struct SmaState {
    window: WindowState,
}

impl SmaState {
    pub fn new(period: usize) -> Self {
        Self {
            window: WindowState::new(period),
        }
    }

    pub fn push(&mut self, value: f64) {
        self.window.push(value);
    }

    pub fn value(&self) -> Option<f64> {
        self.window.mean()
    }
}

/// Incremental canonical SMA-seeded Exponential Moving Average.
#[derive(Debug, Clone)]
pub struct EmaState {
    period: usize,
    alpha: f64,
    seed_sum: f64,
    seed_count: usize,
    value: Option<f64>,
}

impl EmaState {
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "period must be > 0");
        Self {
            period,
            alpha: 2.0 / (period as f64 + 1.0),
            seed_sum: 0.0,
            seed_count: 0,
            value: None,
        }
    }

    pub fn push(&mut self, close: f64) {
        if let Some(prev) = self.value {
            self.value = Some(self.alpha * close + (1.0 - self.alpha) * prev);
            return;
        }
        self.seed_sum += close;
        self.seed_count += 1;
        if self.seed_count == self.period {
            self.value = Some(self.seed_sum / self.period as f64);
        }
    }

    pub fn value(&self) -> Option<f64> {
        self.value
    }
}

/// Incremental Wilder-smoothed Relative Strength Index.
#[derive(Debug, Clone)]
pub struct RsiState {
    period: usize,
    prev_close: Option<f64>,
    seed_gain_sum: f64,
    seed_loss_sum: f64,
    seed_count: usize,
    avg_gain: Option<f64>,
    avg_loss: Option<f64>,
}

impl RsiState {
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "period must be > 0");
        Self {
            period,
            prev_close: None,
            seed_gain_sum: 0.0,
            seed_loss_sum: 0.0,
            seed_count: 0,
            avg_gain: None,
            avg_loss: None,
        }
    }

    pub fn push(&mut self, close: f64) {
        let Some(prev) = self.prev_close else {
            self.prev_close = Some(close);
            return;
        };
        let delta = close - prev;
        let (gain, loss) = if delta >= 0.0 {
            (delta, 0.0)
        } else {
            (0.0, -delta)
        };

        if let (Some(g), Some(l)) = (self.avg_gain, self.avg_loss) {
            let p = self.period as f64;
            self.avg_gain = Some((g * (p - 1.0) + gain) / p);
            self.avg_loss = Some((l * (p - 1.0) + loss) / p);
        } else {
            self.seed_gain_sum += gain;
            self.seed_loss_sum += loss;
            self.seed_count += 1;
            if self.seed_count == self.period {
                let p = self.period as f64;
                self.avg_gain = Some(self.seed_gain_sum / p);
                self.avg_loss = Some(self.seed_loss_sum / p);
            }
        }

        self.prev_close = Some(close);
    }

    pub fn value(&self) -> Option<f64> {
        let g = self.avg_gain?;
        let l = self.avg_loss?;
        if l == 0.0 {
            if g == 0.0 {
                return Some(50.0);
            }
            return Some(100.0);
        }
        let rs = g / l;
        Some(100.0 - 100.0 / (1.0 + rs))
    }
}

/// Incremental Wilder-smoothed Average True Range.
#[derive(Debug, Clone)]
pub struct AtrState {
    period: usize,
    seed_sum: f64,
    seed_count: usize,
    value: Option<f64>,
}

impl AtrState {
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "period must be > 0");
        Self {
            period,
            seed_sum: 0.0,
            seed_count: 0,
            value: None,
        }
    }

    pub fn push(&mut self, high: f64, low: f64, _close: f64, prev_close: Option<f64>) {
        let Some(prev) = prev_close else {
            return;
        };
        let tr = true_range(high, low, prev);
        if let Some(v) = self.value {
            let p = self.period as f64;
            self.value = Some((v * (p - 1.0) + tr) / p);
        } else {
            self.seed_sum += tr;
            self.seed_count += 1;
            if self.seed_count == self.period {
                self.value = Some(self.seed_sum / self.period as f64);
            }
        }
    }

    pub fn value(&self) -> Option<f64> {
        self.value
    }
}

/// Incremental Bollinger Bands with configurable standard deviation multiplier `k`.
#[derive(Debug, Clone)]
pub struct BollingerState {
    window: WindowState,
    k: f64,
    last_close: Option<f64>,
}

impl BollingerState {
    pub fn new(period: usize, k: f64) -> Self {
        Self {
            window: WindowState::new(period),
            k,
            last_close: None,
        }
    }

    pub fn push(&mut self, close: f64) {
        self.window.push(close);
        self.last_close = Some(close);
    }

    pub fn middle(&self) -> Option<f64> {
        self.window.mean()
    }

    pub fn upper(&self) -> Option<f64> {
        Some(self.middle()? + self.k * self.window.stddev()?)
    }

    pub fn lower(&self) -> Option<f64> {
        Some(self.middle()? - self.k * self.window.stddev()?)
    }

    pub fn width(&self) -> Option<f64> {
        let middle = self.middle()?;
        if middle.abs() <= f64::EPSILON {
            return None;
        }
        Some((self.upper()? - self.lower()?) / middle)
    }

    pub fn percent_b(&self) -> Option<f64> {
        let lower = self.lower()?;
        let upper = self.upper()?;
        let denom = upper - lower;
        if denom.abs() <= f64::EPSILON {
            return None;
        }
        Some((self.last_close? - lower) / denom)
    }
}

/// Incremental MACD (fast EMA - slow EMA, signal EMA over MACD line, histogram).
#[derive(Debug, Clone)]
pub struct MacdState {
    fast: EmaState,
    slow: EmaState,
    signal: EmaState,
    line: Option<f64>,
}

impl MacdState {
    pub fn new(fast: usize, slow: usize, signal: usize) -> Self {
        Self {
            fast: EmaState::new(fast),
            slow: EmaState::new(slow),
            signal: EmaState::new(signal),
            line: None,
        }
    }

    pub fn push(&mut self, close: f64) {
        self.fast.push(close);
        self.slow.push(close);
        self.line = match (self.fast.value(), self.slow.value()) {
            (Some(fast), Some(slow)) => {
                let line = fast - slow;
                self.signal.push(line);
                Some(line)
            }
            _ => None,
        };
    }

    pub fn line(&self) -> Option<f64> {
        self.line
    }

    pub fn signal(&self) -> Option<f64> {
        self.signal.value()
    }

    pub fn hist(&self) -> Option<f64> {
        Some(self.line()? - self.signal()?)
    }
}

impl Default for MacdState {
    fn default() -> Self {
        Self::new(12, 26, 9)
    }
}

/// Incremental Donchian channels supporting both pre-push breakout levels and
/// inclusive current-window levels.
#[derive(Debug, Clone)]
pub struct DonchianState {
    highs: WindowState,
    lows: WindowState,
    committed_upper: Option<f64>,
    committed_lower: Option<f64>,
}

impl DonchianState {
    pub fn new(period: usize) -> Self {
        Self {
            highs: WindowState::new(period),
            lows: WindowState::new(period),
            committed_upper: None,
            committed_lower: None,
        }
    }

    pub fn push(&mut self, high: f64, low: f64) {
        self.committed_upper = self.highs.max();
        self.committed_lower = self.lows.min();
        self.highs.push(high);
        self.lows.push(low);
    }

    /// Pre-push upper band — the breakout level in place before the latest bar arrived.
    pub fn upper(&self) -> Option<f64> {
        self.committed_upper
    }

    /// Pre-push lower band.
    pub fn lower(&self) -> Option<f64> {
        self.committed_lower
    }

    pub fn middle(&self) -> Option<f64> {
        Some((self.upper()? + self.lower()?) / 2.0)
    }

    /// Post-push upper band including the latest bar's high.
    pub fn current_upper(&self) -> Option<f64> {
        self.highs.max()
    }

    /// Post-push lower band including the latest bar's low.
    pub fn current_lower(&self) -> Option<f64> {
        self.lows.min()
    }
}

/// Output of [`AdxState`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AdxOutput {
    pub adx: f64,
    pub di_plus: f64,
    pub di_minus: f64,
}

/// Incremental Wilder-smoothed Average Directional Index (ADX, +DI, -DI).
#[derive(Debug, Clone)]
pub struct AdxState {
    period: usize,
    prev_high: Option<f64>,
    prev_low: Option<f64>,
    prev_close: Option<f64>,
    tr_sum: f64,
    dm_plus_sum: f64,
    dm_minus_sum: f64,
    dm_count: usize,
    smoothed_tr: Option<f64>,
    smoothed_dm_plus: Option<f64>,
    smoothed_dm_minus: Option<f64>,
    dx_sum: f64,
    dx_count: usize,
    adx: Option<f64>,
    last_di_plus: f64,
    last_di_minus: f64,
}

impl AdxState {
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "period must be > 0");
        Self {
            period,
            prev_high: None,
            prev_low: None,
            prev_close: None,
            tr_sum: 0.0,
            dm_plus_sum: 0.0,
            dm_minus_sum: 0.0,
            dm_count: 0,
            smoothed_tr: None,
            smoothed_dm_plus: None,
            smoothed_dm_minus: None,
            dx_sum: 0.0,
            dx_count: 0,
            adx: None,
            last_di_plus: 0.0,
            last_di_minus: 0.0,
        }
    }

    pub fn push(&mut self, high: f64, low: f64, close: f64) {
        let (Some(ph), Some(pl), Some(pc)) = (self.prev_high, self.prev_low, self.prev_close)
        else {
            self.prev_high = Some(high);
            self.prev_low = Some(low);
            self.prev_close = Some(close);
            return;
        };
        self.prev_high = Some(high);
        self.prev_low = Some(low);
        self.prev_close = Some(close);

        let tr = true_range(high, low, pc);
        let up_move = high - ph;
        let down_move = pl - low;
        let dm_plus = if up_move > down_move && up_move > 0.0 {
            up_move
        } else {
            0.0
        };
        let dm_minus = if down_move > up_move && down_move > 0.0 {
            down_move
        } else {
            0.0
        };

        let p = self.period as f64;
        if let (Some(str_v), Some(sdp_v), Some(sdm_v)) = (
            self.smoothed_tr,
            self.smoothed_dm_plus,
            self.smoothed_dm_minus,
        ) {
            self.smoothed_tr = Some(str_v - str_v / p + tr);
            self.smoothed_dm_plus = Some(sdp_v - sdp_v / p + dm_plus);
            self.smoothed_dm_minus = Some(sdm_v - sdm_v / p + dm_minus);
        } else {
            self.tr_sum += tr;
            self.dm_plus_sum += dm_plus;
            self.dm_minus_sum += dm_minus;
            self.dm_count += 1;
            if self.dm_count == self.period {
                self.smoothed_tr = Some(self.tr_sum);
                self.smoothed_dm_plus = Some(self.dm_plus_sum);
                self.smoothed_dm_minus = Some(self.dm_minus_sum);
            } else {
                return;
            }
        }

        let tr_s = self.smoothed_tr.unwrap_or(0.0);
        let dp_s = self.smoothed_dm_plus.unwrap_or(0.0);
        let dm_s = self.smoothed_dm_minus.unwrap_or(0.0);
        let di_plus = if tr_s > 0.0 { 100.0 * dp_s / tr_s } else { 0.0 };
        let di_minus = if tr_s > 0.0 { 100.0 * dm_s / tr_s } else { 0.0 };
        self.last_di_plus = di_plus;
        self.last_di_minus = di_minus;

        let di_sum = di_plus + di_minus;
        let dx = if di_sum > 0.0 {
            100.0 * (di_plus - di_minus).abs() / di_sum
        } else {
            0.0
        };

        if let Some(prev_adx) = self.adx {
            self.adx = Some((prev_adx * (p - 1.0) + dx) / p);
        } else {
            self.dx_sum += dx;
            self.dx_count += 1;
            if self.dx_count == self.period {
                self.adx = Some(self.dx_sum / p);
            }
        }
    }

    pub fn value(&self) -> Option<AdxOutput> {
        self.adx.map(|adx| AdxOutput {
            adx,
            di_plus: self.last_di_plus,
            di_minus: self.last_di_minus,
        })
    }
}

/// Output of [`RealizedVolPercentileState`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RealizedVolOutput {
    /// Per-bar log-return population standard deviation over `vol_window`.
    pub realized_vol: f64,
    /// Empirical percentile rank of `realized_vol` within the trailing
    /// `percentile_window` observations, in `[0.0, 100.0]`.
    pub percentile: f64,
}

/// Incremental realized volatility + trailing percentile state.
#[derive(Debug, Clone)]
pub struct RealizedVolPercentileState {
    prev_close: Option<f64>,
    returns_window: WindowState,
    history: VecDeque<f64>,
    percentile_window: usize,
    latest: Option<RealizedVolOutput>,
}

impl RealizedVolPercentileState {
    pub fn new(vol_window: usize, percentile_window: usize) -> Self {
        assert!(vol_window >= 2, "vol_window must be >= 2");
        assert!(percentile_window >= 1, "percentile_window must be >= 1");
        Self {
            prev_close: None,
            returns_window: WindowState::new(vol_window),
            history: VecDeque::with_capacity(percentile_window),
            percentile_window,
            latest: None,
        }
    }

    pub fn push(&mut self, close: f64) {
        if let Some(prev) = self.prev_close {
            if prev > 0.0 && close > 0.0 && prev.is_finite() && close.is_finite() {
                let ret = (close / prev).ln();
                self.returns_window.push(ret);
                if let Some(vol) = self.returns_window.stddev() {
                    if self.history.len() == self.percentile_window {
                        self.history.pop_front();
                    }
                    self.history.push_back(vol);
                    let count_le = self.history.iter().filter(|&&v| v <= vol).count();
                    let percentile = 100.0 * (count_le as f64) / (self.history.len() as f64);
                    self.latest = Some(RealizedVolOutput {
                        realized_vol: vol,
                        percentile: percentile.clamp(0.0, 100.0),
                    });
                }
            }
        }
        self.prev_close = Some(close);
    }

    pub fn value(&self) -> Option<RealizedVolOutput> {
        self.latest
    }
}

/// Ordinary-least-squares slope normalized by the first value in `values`.
/// Returns `None` if fewer than 2 finite values or `values[0]` is zero.
pub fn compute_normalized_slope(values: &[f64]) -> Option<f64> {
    if values.len() < 2 {
        return None;
    }
    let first = values[0];
    if !first.is_finite() || first.abs() < f64::EPSILON {
        return None;
    }
    if values.iter().any(|v| !v.is_finite()) {
        return None;
    }
    let n = values.len() as f64;
    let sum_x: f64 = (0..values.len()).map(|i| i as f64).sum();
    let sum_y: f64 = values.iter().sum();
    let sum_xx: f64 = (0..values.len()).map(|i| (i as f64) * (i as f64)).sum();
    let sum_xy: f64 = values
        .iter()
        .enumerate()
        .map(|(i, &y)| (i as f64) * y)
        .sum();
    let denom = n * sum_xx - sum_x * sum_x;
    if denom.abs() < f64::EPSILON {
        return None;
    }
    let slope = (n * sum_xy - sum_x * sum_y) / denom;
    Some(slope / first)
}

// ---------------------------------------------------------------------------
// Batch slice helpers backed by the incremental state machines above
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct BollingerBands {
    pub middle: Vec<f64>,
    pub upper: Vec<f64>,
    pub lower: Vec<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Macd {
    pub macd: Vec<f64>,
    pub signal: Vec<f64>,
    pub histogram: Vec<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Donchian {
    pub upper: Vec<f64>,
    pub lower: Vec<f64>,
}

/// Simple moving average over `period` (`NaN` while warming up).
pub fn sma(prices: &[f64], period: usize) -> Vec<f64> {
    let mut state = SmaState::new(period);
    prices
        .iter()
        .map(|&p| {
            state.push(p);
            state.value().unwrap_or(f64::NAN)
        })
        .collect()
}

/// Canonical SMA-seeded exponential moving average (`NaN` while warming up).
pub fn ema(prices: &[f64], period: usize) -> Vec<f64> {
    let mut state = EmaState::new(period);
    prices
        .iter()
        .map(|&p| {
            state.push(p);
            state.value().unwrap_or(f64::NAN)
        })
        .collect()
}

/// Wilder-smoothed RSI (`NaN` while warming up).
pub fn rsi(prices: &[f64], period: usize) -> Vec<f64> {
    let mut state = RsiState::new(period);
    prices
        .iter()
        .map(|&p| {
            state.push(p);
            state.value().unwrap_or(f64::NAN)
        })
        .collect()
}

/// Bollinger Bands `(middle, upper, lower)` with population standard deviation.
pub fn bollinger(prices: &[f64], period: usize, k: f64) -> BollingerBands {
    let mut state = BollingerState::new(period, k);
    let mut middle = Vec::with_capacity(prices.len());
    let mut upper = Vec::with_capacity(prices.len());
    let mut lower = Vec::with_capacity(prices.len());
    for &p in prices {
        state.push(p);
        middle.push(state.middle().unwrap_or(f64::NAN));
        upper.push(state.upper().unwrap_or(f64::NAN));
        lower.push(state.lower().unwrap_or(f64::NAN));
    }
    BollingerBands {
        middle,
        upper,
        lower,
    }
}

/// Wilder-smoothed Average True Range (`NaN` while warming up).
pub fn atr(high: &[f64], low: &[f64], close: &[f64], period: usize) -> Vec<f64> {
    assert_eq!(high.len(), low.len());
    assert_eq!(low.len(), close.len());
    let mut state = AtrState::new(period);
    let mut out = Vec::with_capacity(close.len());
    let mut prev_close = None;
    for i in 0..close.len() {
        state.push(high[i], low[i], close[i], prev_close);
        prev_close = Some(close[i]);
        out.push(state.value().unwrap_or(f64::NAN));
    }
    out
}

/// Latest Wilder-smoothed ATR value over equal-length OHLC slices (`None` while warming up).
pub fn compute_atr_ohlc(high: &[f64], low: &[f64], close: &[f64], period: usize) -> Option<f64> {
    assert_eq!(high.len(), low.len());
    assert_eq!(low.len(), close.len());
    let mut state = AtrState::new(period);
    let mut prev_close = None;
    for i in 0..close.len() {
        state.push(high[i], low[i], close[i], prev_close);
        prev_close = Some(close[i]);
    }
    state.value()
}

/// Latest Wilder-smoothed ADX (+DI / -DI) over equal-length OHLC slices (`None` while warming up).
pub fn compute_adx_ohlc(
    high: &[f64],
    low: &[f64],
    close: &[f64],
    period: usize,
) -> Option<AdxOutput> {
    assert_eq!(high.len(), low.len());
    assert_eq!(low.len(), close.len());
    let mut state = AdxState::new(period);
    for i in 0..close.len() {
        state.push(high[i], low[i], close[i]);
    }
    state.value()
}

/// MACD `(macd, signal, histogram)`.
pub fn macd(prices: &[f64], fast: usize, slow: usize, signal: usize) -> Macd {
    let mut state = MacdState::new(fast, slow, signal);
    let mut macd_line = Vec::with_capacity(prices.len());
    let mut signal_line = Vec::with_capacity(prices.len());
    let mut histogram = Vec::with_capacity(prices.len());
    for &p in prices {
        state.push(p);
        macd_line.push(state.line().unwrap_or(f64::NAN));
        signal_line.push(state.signal().unwrap_or(f64::NAN));
        histogram.push(state.hist().unwrap_or(f64::NAN));
    }
    Macd {
        macd: macd_line,
        signal: signal_line,
        histogram,
    }
}

/// Inclusive rolling `period` Donchian channels (`NaN` while warming up).
pub fn donchian(high: &[f64], low: &[f64], period: usize) -> Donchian {
    assert_eq!(high.len(), low.len());
    let mut state = DonchianState::new(period);
    let mut upper = Vec::with_capacity(high.len());
    let mut lower = Vec::with_capacity(low.len());
    for i in 0..high.len() {
        state.push(high[i], low[i]);
        upper.push(state.current_upper().unwrap_or(f64::NAN));
        lower.push(state.current_lower().unwrap_or(f64::NAN));
    }
    Donchian { upper, lower }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_opt_nan_eq(actual: &[f64], expected: &[f64], tol: f64) {
        assert_eq!(actual.len(), expected.len());
        for (i, (a, e)) in actual.iter().zip(expected.iter()).enumerate() {
            match (a.is_nan(), e.is_nan()) {
                (true, true) => {}
                (false, false) => assert!(
                    (a - e).abs() < tol,
                    "idx {i}: actual={a}, expected={e}"
                ),
                _ => panic!("idx {i}: NaN mismatch actual={a}, expected={e}"),
            }
        }
    }

    #[test]
    fn ema_is_sma_seeded_and_matches_batch() {
        let prices = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
        let mut inc = EmaState::new(3);
        let mut inc_out = Vec::new();
        for &p in &prices {
            inc.push(p);
            inc_out.push(inc.value().unwrap_or(f64::NAN));
        }
        let batch = ema(&prices, 3);
        let expected = [f64::NAN, f64::NAN, 2.0, 3.0, 4.0, 5.0];
        assert_opt_nan_eq(&inc_out, &expected, 1e-12);
        assert_opt_nan_eq(&batch, &expected, 1e-12);
    }

    #[test]
    fn rsi_handles_constant_and_wilder_smoothing() {
        let const_prices = vec![10.0; 20];
        let r = rsi(&const_prices, 14);
        assert!(r[..14].iter().all(|v| v.is_nan()));
        assert!((r[14] - 50.0).abs() < 1e-12);

        let prices = [10.0, 12.0, 11.0, 14.0, 13.0, 16.0];
        let mut inc = RsiState::new(2);
        let inc_vals: Vec<f64> = prices
            .iter()
            .map(|&p| {
                inc.push(p);
                inc.value().unwrap_or(f64::NAN)
            })
            .collect();
        let batch = rsi(&prices, 2);
        assert_opt_nan_eq(&inc_vals, &batch, 1e-12);
        assert!((batch[2] - (100.0 - 100.0 / 3.0)).abs() < 1e-12);
    }

    #[test]
    fn atr_incremental_matches_batch_and_compute_atr_ohlc() {
        let high = [10.0, 12.0, 11.0, 14.0, 13.0];
        let low = [8.0, 9.0, 9.0, 10.0, 11.0];
        let close = [9.0, 11.0, 10.0, 12.0, 12.0];
        let batch = atr(&high, &low, &close, 2);
        let expected = [f64::NAN, f64::NAN, 2.5, 3.25, 2.625];
        assert_opt_nan_eq(&batch, &expected, 1e-12);
        assert_eq!(compute_atr_ohlc(&high, &low, &close, 2), Some(2.625));
    }

    #[test]
    fn macd_and_bollinger_and_donchian_parity() {
        let prices = [1.0, 3.0, 2.0, 6.0, 4.0, 7.0, 5.0, 9.0];
        let m = macd(&prices, 2, 3, 2);
        assert!(m.macd[0].is_nan() && m.macd[1].is_nan());
        assert!((m.macd[2] - 0.0).abs() < 1e-12);
        assert!((m.signal[3] - 1.0 / 3.0).abs() < 1e-12);
        assert!((m.histogram[3] - 1.0 / 3.0).abs() < 1e-12);

        let bb = bollinger(&[2.0, 4.0, 6.0, 8.0, 10.0], 3, 2.0);
        let sigma = (8.0_f64 / 3.0).sqrt();
        assert!((bb.middle[2] - 4.0).abs() < 1e-12);
        assert!((bb.upper[2] - (4.0 + 2.0 * sigma)).abs() < 1e-12);
        assert!((bb.lower[2] - (4.0 - 2.0 * sigma)).abs() < 1e-12);

        let mut d = DonchianState::new(2);
        d.push(5.0, 1.0);
        assert_eq!(d.upper(), None);
        assert_eq!(d.current_upper(), None);
        d.push(7.0, 2.0);
        assert_eq!(d.upper(), None);
        assert_eq!(d.current_upper(), Some(7.0));
        assert_eq!(d.current_lower(), Some(1.0));
        d.push(6.0, 3.0);
        assert_eq!(d.upper(), Some(7.0));
        assert_eq!(d.lower(), Some(1.0));
        assert_eq!(d.current_upper(), Some(7.0));
        assert_eq!(d.current_lower(), Some(2.0));
    }

    #[test]
    fn adx_distinguishes_strong_trend_from_flat_chop() {
        // Strong persistent uptrend
        let mut high = Vec::new();
        let mut low = Vec::new();
        let mut close = Vec::new();
        for i in 0..60 {
            let c = 100.0 + (i as f64) * 1.5;
            high.push(c + 0.5);
            low.push(c - 0.3);
            close.push(c);
        }
        let trend = compute_adx_ohlc(&high, &low, &close, 14).expect("adx warm");
        assert!(trend.adx > 40.0, "expected high ADX, got {}", trend.adx);
        assert!(trend.di_plus > trend.di_minus);

        // Flat chop
        let mut ch_high = Vec::new();
        let mut ch_low = Vec::new();
        let mut ch_close = Vec::new();
        for i in 0..60 {
            let c = 100.0 + if i % 2 == 0 { 0.4 } else { -0.4 };
            ch_high.push(101.0);
            ch_low.push(99.0);
            ch_close.push(c);
        }
        let chop = compute_adx_ohlc(&ch_high, &ch_low, &ch_close, 14).expect("adx warm");
        assert!(chop.adx < 15.0, "expected low ADX in chop, got {}", chop.adx);
    }

    #[test]
    fn realized_vol_percentile_tracks_regime_expansion() {
        let mut state = RealizedVolPercentileState::new(5, 20);
        // Calm period
        for i in 0..30 {
            state.push(100.0 + ((i % 2) as f64) * 0.05);
        }
        let calm = state.value().expect("vol warm");
        assert!(calm.realized_vol < 0.002);

        // Sudden vol spike
        for i in 0..6 {
            let px = if i % 2 == 0 { 100.0 } else { 108.0 };
            state.push(px);
        }
        let spike = state.value().expect("spike warm");
        assert!(spike.realized_vol > calm.realized_vol * 5.0);
        assert!((0.0..=100.0).contains(&spike.percentile));
        assert!(spike.percentile >= 90.0);
    }

    #[test]
    fn normalized_slope_handles_up_down_flat_and_degenerate() {
        assert_eq!(compute_normalized_slope(&[100.0]), None);
        assert_eq!(compute_normalized_slope(&[0.0, 1.0]), None);
        let up = compute_normalized_slope(&[100.0, 101.0, 102.0, 103.0]).unwrap();
        assert!((up - 0.01).abs() < 1e-12);
        let down = compute_normalized_slope(&[100.0, 99.0, 98.0, 97.0]).unwrap();
        assert!((down + 0.01).abs() < 1e-12);
        let flat = compute_normalized_slope(&[100.0, 100.0, 100.0]).unwrap();
        assert!(flat.abs() < 1e-12);
    }
}
