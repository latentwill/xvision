// frontend/web/src/features/agent-runs/cards/StageCards.test.tsx
import { describe, expect, test, vi } from "vitest";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { RunSpan } from "@/api/types-agent-runs";
import { formatDurationUs, spanDurationUs } from "../format-duration";
import { FlameGraph } from "../FlameGraph";
import { OnnxMetaCard } from "./OnnxMetaCard";
import { StageBVetoCard } from "./StageBVetoCard";
import { ExecutionPolicyCard } from "./ExecutionPolicyCard";
import { ExitEngineCard } from "./ExitEngineCard";
import { RegimeEvalCard } from "./RegimeEvalCard";
import { DecisionPipelineStepper } from "./DecisionPipelineStepper";

function mkSpan(p: Partial<RunSpan> & Pick<RunSpan, "span_id" | "name" | "kind">): RunSpan {
  return {
    parent_span_id: null,
    started_at: "2026-06-14T10:00:00.000Z",
    finished_at: "2026-06-14T10:00:01.000Z",
    status: "ok",
    attributes: {},
    ...p,
  };
}

describe("formatDurationUs", () => {
  test("formats microseconds, milliseconds, and seconds cleanly", () => {
    expect(formatDurationUs(42)).toBe("42µs");
    expect(formatDurationUs(1460)).toBe("1.5ms");
    expect(formatDurationUs(1_500_000)).toBe("1.50s");
    expect(formatDurationUs(null, 1500)).toBe("1.50s");
    expect(formatDurationUs(null, null)).toBe("…");
  });

  test("spanDurationUs prefers recorded duration_us over ISO timestamps", () => {
    const s = mkSpan({
      span_id: "s1",
      name: "onnx",
      kind: "meta.onnx",
      duration_us: 320,
    });
    expect(spanDurationUs(s)).toBe(320);
  });
});

describe("Wave 4 structured stage cards", () => {
  test("OnnxMetaCard renders SVG probability gauge, take/veto pill, and features", () => {
    render(
      <OnnxMetaCard
        durationUs={185}
        attrs={{
          p_win: 0.72,
          threshold: 0.58,
          size_mult: 1.25,
          vetoed: false,
          direction: "long",
          signal_name: "ema_breakout",
          path: "/models/btc_meta_v2.onnx",
          rationale: "Above 0.58 calibrated edge",
          features: { ret_1h: 0.0124, rsi_14: 61.5 },
        }}
      />,
    );
    expect(screen.getByTestId("span-inspector-onnx-meta")).toHaveTextContent("TAKE");
    expect(screen.getByTestId("span-inspector-onnx-meta")).toHaveTextContent("72.0%");
    expect(screen.getByTestId("span-inspector-onnx-meta")).toHaveTextContent("185µs");
    expect(screen.getByTestId("causal-feature-snapshot")).toHaveTextContent("rsi_14");
  });

  test("StageBVetoCard surfaces veto verdict, fallback flag, and model metadata", () => {
    render(
      <StageBVetoCard
        attrs={{
          vetoed: true,
          action: "hold",
          size_mult: 0,
          model: "claude-sonnet-4",
          input_tokens: 410,
          output_tokens: 65,
          latency_us: 420_000,
          parse_fallback: true,
          rationale: "Funding spike into resistance",
        }}
      />,
    );
    const card = screen.getByTestId("span-inspector-stage-b-veto");
    expect(card).toHaveTextContent("VETOED");
    expect(card).toHaveTextContent("PARSE FALLBACK");
    expect(card).toHaveTextContent("claude-sonnet-4");
  });

  test("ExecutionPolicyCard displays maker/fallback badges and applied bps", () => {
    render(
      <ExecutionPolicyCard
        attrs={{
          order_kind: "post_only_limit",
          post_only: true,
          touched: false,
          fallback_to_taker: true,
          limit_price: 68120.5,
          fee_bps_applied: 5.5,
          asset: "BTC/USDT",
        }}
      />,
    );
    const card = screen.getByTestId("span-inspector-execution-policy");
    expect(card).toHaveTextContent("POST-ONLY");
    expect(card).toHaveTextContent("TAKER FALLBACK");
    expect(card).toHaveTextContent("5.50 bps");
  });

  test("ExitEngineCard displays rule, partial percentage, breakeven badge, and PnL", () => {
    render(
      <ExitEngineCard
        attrs={{
          rule: "trailing_stop",
          signal_kind: "partial_exit",
          close_fraction: 0.5,
          trigger_price: 69400,
          fill_price: 69385,
          hwm_price: 70200,
          breakeven_active: true,
          bars_held: 14,
          pnl: 142.35,
        }}
      />,
    );
    const card = screen.getByTestId("span-inspector-exit-engine");
    expect(card).toHaveTextContent("PARTIAL 50%");
    expect(card).toHaveTextContent("BREAKEVEN ARMED");
    expect(card).toHaveTextContent("+$142.35");
  });

  test("RegimeEvalCard renders transition arrow and confidence", () => {
    render(
      <RegimeEvalCard
        attrs={{
          from: "ranging",
          to: "trending",
          asset: "ETH/USDT",
          confidence: 0.84,
        }}
      />,
    );
    const card = screen.getByTestId("span-inspector-regime-eval");
    expect(card).toHaveTextContent("ranging");
    expect(card).toHaveTextContent("trending");
    expect(card).toHaveTextContent("84.0%");
  });

  test("DecisionPipelineStepper renders stages in pipeline order and triggers selection", async () => {
    const decision = mkSpan({
      span_id: "d1",
      name: "decision #7",
      kind: "agent.decision",
      decision_idx: 7,
    });
    const onnx = mkSpan({
      span_id: "o1",
      parent_span_id: "d1",
      name: "take",
      kind: "meta.onnx",
      duration_us: 210,
      decision_idx: 7,
    });
    const regime = mkSpan({
      span_id: "r1",
      parent_span_id: "d1",
      name: "ranging->trending",
      kind: "regime.eval",
      duration_us: 35,
      decision_idx: 7,
    });
    const onSelect = vi.fn();
    render(
      <DecisionPipelineStepper
        decisionSpan={decision}
        allSpans={[decision, onnx, regime]}
        onSelectSpan={onSelect}
      />,
    );
    const buttons = screen.getByTestId("decision-pipeline-stepper").querySelectorAll("button");
    expect(buttons).toHaveLength(2);
    expect(buttons[0]).toHaveTextContent("REGIM");
    expect(buttons[1]).toHaveTextContent("ONNX");
    await userEvent.click(buttons[1]);
    expect(onSelect).toHaveBeenCalledWith("o1");
  });

  test("FlameGraph LOG µs mode gives sub-ms spans readable width", async () => {
    const spans: RunSpan[] = [
      mkSpan({
        span_id: "llm",
        name: "stage_b",
        kind: "stage_b.veto",
        started_at: "2026-06-14T10:00:00.000Z",
        finished_at: "2026-06-14T10:00:02.000Z",
        duration_us: 2_000_000,
      }),
      mkSpan({
        span_id: "onnx",
        name: "onnx",
        kind: "meta.onnx",
        started_at: "2026-06-14T10:00:00.000Z",
        finished_at: "2026-06-14T10:00:00.000Z",
        duration_us: 150,
      }),
    ];
    render(<FlameGraph spans={spans} selectedSpanId={null} onSelect={() => {}} />);
    await userEvent.click(screen.getByRole("button", { name: /log µs/i }));
    const bar = screen.getByTestId("flame-bar-onnx");
    expect(parseFloat(bar.style.width)).toBeGreaterThan(20);
  });
});
