// This file mirrors crates/xvision-engine/src/eval/store.rs DecisionTelemetry (migration 079).

export type DecisionTelemetry = {
  aggressor_side?: string | null;
  fill_branch?: string | null;
  slip_bps_applied?: number | null;
  spread_bps_applied?: number | null;
  fee_bps_applied?: number | null;
  fee_source?: string | null;
  volume_share?: number | null;
  volume_cap_bound?: boolean | null;
  order_kind?: string | null;
  post_only?: boolean | null;
  fallback_to_taker?: boolean | null;
  onnx_p_win?: number | null;
  onnx_threshold?: number | null;
  onnx_size_mult?: number | null;
  onnx_latency_us?: number | null;
  stage_b_backend?: string | null;
  stage_b_vetoed?: boolean | null;
  exit_engine_rule?: string | null;
  hwm_price?: number | null;
  trail_stop_price?: number | null;
  breakeven_active?: boolean | null;
  regime_label?: string | null;
};
