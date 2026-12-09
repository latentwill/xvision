import { useEffect, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Card } from "@/components/primitives/Card";
import { Pill } from "@/components/primitives/Pill";
import { ApiError } from "@/api/client";
import {
  getDecisionModels,
  settingsKeys,
  testOnnxModel,
  testVertexDecisionModel,
  updateDecisionModels,
  type DecisionModelBackendKind,
  type DecisionModelsSnapshot,
  type TestOnnxResult,
  type TestVertexDecisionModelReport,
  type VertexAiDecisionConfig,
} from "@/api/settings";

function errText(err: unknown): string {
  if (err instanceof ApiError) return err.message;
  if (err instanceof Error) return err.message;
  return String(err);
}

export function SettingsDecisionModelsRoute() {
  const qc = useQueryClient();
  const q = useQuery({
    queryKey: settingsKeys.decisionModels(),
    queryFn: getDecisionModels,
  });

  const [enabled, setEnabled] = useState(true);
  const [defaultBackend, setDefaultBackend] =
    useState<DecisionModelBackendKind>("onnx_meta_model");
  const [threshold, setThreshold] = useState(0.52);
  const [sizingCurve, setSizingCurve] = useState("quarter_kelly");
  const [onnxModelsDir, setOnnxModelsDir] = useState("");
  const [vertex, setVertex] = useState<VertexAiDecisionConfig>({
    enabled: true,
    gcp_project: "",
    location: "global",
    gcp_account: "",
    model: "google/gemini-3.8-flash",
    use_cloud_credits_adc: true,
  });
  const [savedNote, setSavedNote] = useState<string | null>(null);
  const [testReport, setTestReport] =
    useState<TestVertexDecisionModelReport | null>(null);

  useEffect(() => {
    if (!q.data) return;
    const c = q.data.config;
    setEnabled(c.enabled);
    setDefaultBackend(c.default_backend);
    setThreshold(c.default_threshold);
    setSizingCurve(c.default_sizing_curve);
    setOnnxModelsDir(c.onnx_models_dir ?? "");
    setVertex({
      ...c.vertex_ai,
      gcp_account: c.vertex_ai.gcp_account ?? "",
    });
  }, [q.data]);

  const saveMutation = useMutation({
    mutationFn: (registerVertexProvider: boolean) =>
      updateDecisionModels({
        enabled,
        default_backend: defaultBackend,
        default_threshold: threshold,
        default_sizing_curve: sizingCurve,
        onnx_models_dir: onnxModelsDir,
        vertex_ai: {
          ...vertex,
          gcp_account: vertex.gcp_account?.trim() ? vertex.gcp_account.trim() : null,
        },
        register_vertex_provider: registerVertexProvider,
      }),
    onSuccess: (snap: DecisionModelsSnapshot, registerVertexProvider) => {
      qc.setQueryData(settingsKeys.decisionModels(), snap);
      if (registerVertexProvider) {
        qc.invalidateQueries({ queryKey: settingsKeys.providers() });
      }
      setSavedNote(
        registerVertexProvider
          ? "Saved & registered vertex-ai provider."
          : "Decision model settings saved.",
      );
      window.setTimeout(() => setSavedNote(null), 2500);
    },
  });

  const testVertexMutation = useMutation({
    mutationFn: () =>
      testVertexDecisionModel({
        gcp_project: vertex.gcp_project,
        location: vertex.location,
        gcp_account: vertex.gcp_account?.trim() || null,
        model: vertex.model,
      }),
    onSuccess: (report) => setTestReport(report),
  });

  const [onnxTestResults, setOnnxTestResults] = useState<
    Record<string, TestOnnxResult>
  >({});
  const [testingOnnxPath, setTestingOnnxPath] = useState<string | null>(null);

  const testOnnxMutation = useMutation({
    mutationFn: async (path: string) => {
      setTestingOnnxPath(path);
      return testOnnxModel({ path, threshold });
    },
    onSuccess: (res) => {
      setOnnxTestResults((prev) => ({ ...prev, [res.path]: res }));
      setTestingOnnxPath(null);
    },
    onError: () => {
      setTestingOnnxPath(null);
    },
  });

  if (q.isLoading) {
    return (
      <Card className="p-5">
        <p className="text-[13px] text-text-2">Loading decision models…</p>
      </Card>
    );
  }

  if (q.isError) {
    return (
      <Card className="p-5">
        <p role="alert" className="text-[13px] text-danger">
          Failed to load decision model settings: {errText(q.error)}
        </p>
      </Card>
    );
  }

  const snap = q.data!;
  const isDirty =
    enabled !== snap.config.enabled ||
    defaultBackend !== snap.config.default_backend ||
    threshold !== snap.config.default_threshold ||
    sizingCurve !== snap.config.default_sizing_curve ||
    onnxModelsDir !== (snap.config.onnx_models_dir ?? "") ||
    vertex.enabled !== snap.config.vertex_ai.enabled ||
    vertex.gcp_project !== snap.config.vertex_ai.gcp_project ||
    vertex.location !== snap.config.vertex_ai.location ||
    (vertex.gcp_account ?? "") !== (snap.config.vertex_ai.gcp_account ?? "") ||
    vertex.model !== snap.config.vertex_ai.model ||
    vertex.use_cloud_credits_adc !== snap.config.vertex_ai.use_cloud_credits_adc;

  return (
    <div className="space-y-5">
      {/* Shared save bar covering Defaults, Vertex AI, and ONNX settings */}
      <div className="flex flex-wrap items-center justify-between gap-3 rounded-card border border-border bg-surface-card px-4 py-3">
        <div className="flex items-center gap-2 text-[12px]">
          <span className="font-mono uppercase tracking-[0.14em] text-text-3">
            Decision Models
          </span>
          {isDirty ? (
            <Pill tone="warn">Unsaved changes</Pill>
          ) : (
            <Pill tone="default">Synced</Pill>
          )}
          {savedNote ? (
            <span className="text-gold font-medium">{savedNote}</span>
          ) : null}
          {saveMutation.isError ? (
            <span role="alert" className="text-danger">
              {errText(saveMutation.error)}
            </span>
          ) : null}
        </div>
        <button
          type="button"
          onClick={() => saveMutation.mutate(false)}
          disabled={saveMutation.isPending}
          className="px-3.5 py-1.5 rounded text-[13px] font-medium bg-gold text-bg hover:bg-gold-soft disabled:opacity-40 transition-colors"
        >
          {saveMutation.isPending ? "Saving…" : "Save settings"}
        </button>
      </div>
      {/* Feature overview & default backend */}
      <Card className="p-5 space-y-4">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div>
            <h2 className="text-[15px] font-semibold text-text">
              Fast Decision Models
            </h2>
            <p className="text-[12px] text-text-2 mt-0.5">
              Eliminate LLM dispatch stalls with sub-millisecond in-process Rust ONNX
              meta-labeling or local Google Vertex AI (cloud credits).
            </p>
          </div>
          <label className="inline-flex items-center gap-2 text-[13px] text-text cursor-pointer">
            <input
              type="checkbox"
              checked={enabled}
              onChange={(e) => setEnabled(e.target.checked)}
              aria-label="Enable fast decision models"
              className="rounded border-border"
            />
            Enabled
          </label>
        </div>

        <div className="grid grid-cols-1 sm:grid-cols-3 gap-4">
          <div className="flex flex-col gap-1">
            <label
              htmlFor="dm-default-backend"
              className="text-[12px] text-text-2"
            >
              Default Stage-B backend
            </label>
            <select
              id="dm-default-backend"
              value={defaultBackend}
              onChange={(e) =>
                setDefaultBackend(e.target.value as DecisionModelBackendKind)
              }
              className="rounded border border-border bg-surface-elev px-2.5 py-1.5 text-[13px] text-text focus:outline-none focus:border-text-3"
            >
              <option value="onnx_meta_model">
                ONNX Meta-Labeling (&lt;1ms Rust)
              </option>
              <option value="vertex_ai">
                Google Vertex AI (Cloud Credits)
              </option>
              <option value="dspy_llm">DSPy LLM Veto Slot</option>
            </select>
          </div>

          <div className="flex flex-col gap-1">
            <label htmlFor="dm-threshold" className="text-[12px] text-text-2">
              Default P(win) threshold
            </label>
            <input
              id="dm-threshold"
              type="number"
              min={0.01}
              max={0.99}
              step={0.01}
              value={threshold}
              onChange={(e) => setThreshold(parseFloat(e.target.value) || 0.52)}
              className="rounded border border-border bg-surface-elev px-2.5 py-1.5 text-[13px] text-text focus:outline-none focus:border-text-3"
            />
          </div>

          <div className="flex flex-col gap-1">
            <label htmlFor="dm-sizing" className="text-[12px] text-text-2">
              Default sizing curve
            </label>
            <select
              id="dm-sizing"
              value={sizingCurve}
              onChange={(e) => setSizingCurve(e.target.value)}
              className="rounded border border-border bg-surface-elev px-2.5 py-1.5 text-[13px] text-text focus:outline-none focus:border-text-3"
            >
              <option value="quarter_kelly">
                Quarter-Kelly (skip &lt; thresh, scale to 0.80)
              </option>
              <option value="linear">Linear ramp</option>
              <option value="step">Step (fixed size)</option>
            </select>
          </div>
        </div>
      </Card>

      {/* Local Google Vertex AI (Cloud Credits) */}
      <Card className="p-5 space-y-4">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div>
            <h3 className="text-[14px] font-semibold text-text">
              Google Vertex AI (Local Cloud Credits)
            </h3>
            <p className="text-[12px] text-text-2 mt-0.5">
              Authenticates automatically via local Google ADC /{" "}
              <code className="font-mono">gcloud</code> OAuth2 over IPv4 without
              storing static API keys.
            </p>
          </div>
          <div className="flex items-center gap-2">
            <Pill tone={snap.vertex_auth.available ? "info" : "warn"}>
              {snap.vertex_auth.available
                ? `ADC ready (${snap.vertex_auth.source})`
                : "ADC not detected"}
            </Pill>
            {snap.vertex_provider_registered ? (
              <Pill tone="gold">Provider registered</Pill>
            ) : null}
          </div>
        </div>

        <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
          <div className="flex flex-col gap-1">
            <label htmlFor="vertex-project" className="text-[12px] text-text-2">
              GCP Project ID
            </label>
            <input
              id="vertex-project"
              type="text"
              value={vertex.gcp_project}
              placeholder="e.g. gen-lang-client-0394571659"
              onChange={(e) =>
                setVertex((v) => ({ ...v, gcp_project: e.target.value }))
              }
              className="rounded border border-border bg-surface-elev px-2.5 py-1.5 text-[13px] text-text focus:outline-none focus:border-text-3"
            />
          </div>

          <div className="flex flex-col gap-1">
            <label
              htmlFor="vertex-location"
              className="text-[12px] text-text-2"
            >
              Location
            </label>
            <input
              id="vertex-location"
              type="text"
              value={vertex.location}
              placeholder="global"
              onChange={(e) =>
                setVertex((v) => ({ ...v, location: e.target.value }))
              }
              className="rounded border border-border bg-surface-elev px-2.5 py-1.5 text-[13px] text-text focus:outline-none focus:border-text-3"
            />
          </div>

          <div className="flex flex-col gap-1">
            <label htmlFor="vertex-account" className="text-[12px] text-text-2">
              GCP Account (optional)
            </label>
            <input
              id="vertex-account"
              type="text"
              value={vertex.gcp_account ?? ""}
              placeholder={
                snap.vertex_auth.detected_account ?? "you@domain.com"
              }
              onChange={(e) =>
                setVertex((v) => ({ ...v, gcp_account: e.target.value }))
              }
              className="rounded border border-border bg-surface-elev px-2.5 py-1.5 text-[13px] text-text focus:outline-none focus:border-text-3"
            />
          </div>

          <div className="flex flex-col gap-1">
            <label htmlFor="vertex-model" className="text-[12px] text-text-2">
              Decision Model ID
            </label>
            <input
              id="vertex-model"
              type="text"
              value={vertex.model}
              placeholder="google/gemini-3.8-flash"
              onChange={(e) =>
                setVertex((v) => ({ ...v, model: e.target.value }))
              }
              className="rounded border border-border bg-surface-elev px-2.5 py-1.5 text-[13px] text-text focus:outline-none focus:border-text-3"
            />
          </div>
        </div>

        <label className="inline-flex items-center gap-2 text-[12.5px] text-text-2 cursor-pointer select-none">
          <input
            type="checkbox"
            checked={vertex.use_cloud_credits_adc}
            onChange={(e) =>
              setVertex((v) => ({ ...v, use_cloud_credits_adc: e.target.checked }))
            }
            className="h-4 w-4 accent-gold rounded border-border"
          />
          Use GCP cloud credits via local ADC / gcloud OAuth2
        </label>

        <div className="flex flex-wrap items-center gap-3">
          <button
            type="button"
            onClick={() => saveMutation.mutate(true)}
            disabled={saveMutation.isPending || !vertex.gcp_project.trim()}
            className="px-3.5 py-1.5 rounded text-[13px] border border-border text-text hover:border-text-3 disabled:opacity-40"
          >
            Save &amp; register vertex-ai provider
          </button>

          <button
            type="button"
            onClick={() => testVertexMutation.mutate()}
            disabled={testVertexMutation.isPending}
            className="px-3.5 py-1.5 rounded text-[13px] border border-border text-text-2 hover:text-text hover:border-text-3 disabled:opacity-40"
          >
            {testVertexMutation.isPending ? "Testing…" : "Test Vertex AI"}
          </button>
        </div>

        {testReport ? (
          <div
            className={`rounded border px-3 py-2 text-[12px] ${
              testReport.ok
                ? "border-success/40 bg-success/5 text-text"
                : "border-danger/40 bg-danger/5 text-danger"
            }`}
          >
            <div className="font-medium">
              {testReport.ok
                ? `Vertex AI connected (${testReport.latency_ms} ms via ${testReport.auth_source})`
                : `Vertex AI probe failed (${testReport.latency_ms} ms)`}
            </div>
            {testReport.response_preview ? (
              <div className="text-text-2 mt-0.5 font-mono">
                {testReport.response_preview}
              </div>
            ) : null}
            {testReport.error ? (
              <div className="mt-0.5">{testReport.error}</div>
            ) : null}
          </div>
        ) : null}
      </Card>

      {/* Tabular ONNX Meta-Labeling Models */}
      <Card className="p-5 space-y-4">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div>
            <h3 className="text-[14px] font-semibold text-text">
              Tabular Meta-Labeling Models (In-Process Rust ONNX)
            </h3>
            <p className="text-[12px] text-text-2 mt-0.5">
              Trained via Purged Walk-Forward CV with a 48h embargo (
              <code className="font-mono">xvn decision-model train</code>) and
              executed in &lt;1ms via <code className="font-mono">ort</code>.
            </p>
          </div>
          <Pill tone="default">{snap.onnx_models.length} models</Pill>
        </div>

        <div className="flex flex-col gap-1">
          <label htmlFor="onnx-models-dir" className="text-[12px] text-text-2">
            ONNX models directory (resolved:{" "}
            <code className="font-mono">{snap.onnx_models_dir}</code>)
          </label>
          <input
            id="onnx-models-dir"
            type="text"
            value={onnxModelsDir}
            placeholder="models/meta"
            onChange={(e) => setOnnxModelsDir(e.target.value)}
            className="w-full sm:w-96 rounded border border-border bg-surface-elev px-2.5 py-1.5 text-[13px] text-text focus:outline-none focus:border-text-3"
          />
        </div>

        {snap.onnx_models.length === 0 ? (
          <div className="rounded border border-border-soft bg-surface-elev px-3 py-3 text-[12px] text-text-2">
            No <code className="font-mono">.onnx</code> meta-models found yet.
            Train one with{" "}
            <code className="font-mono">
              xvn decision-model train --cohort-dir &lt;dir&gt; --out
              models/meta/strat.onnx
            </code>
            .
          </div>
        ) : (
          <div className="divide-y divide-border-soft rounded border border-border-soft">
            {snap.onnx_models.map((m) => (
              <div
                key={m.path}
                className="flex flex-wrap items-center justify-between gap-3 px-3 py-2.5 text-[12px]"
              >
                <div>
                  <div className="font-medium text-text">
                    {m.name}{" "}
                    <span className="text-text-2 font-normal">
                      ({m.model_type}, {m.feature_count} features)
                    </span>
                  </div>
                  <div className="font-mono text-[11px] text-text-2">
                    {m.path}
                  </div>
                </div>
                <div className="flex flex-wrap items-center gap-2">
                  <Pill tone="default">{m.embargo_hours}h embargo</Pill>
                  {m.oof_auc != null ? (
                    <Pill tone={m.oof_auc >= 0.55 ? "gold" : "warn"}>
                      AUC {m.oof_auc.toFixed(3)}
                    </Pill>
                  ) : null}
                  {m.recommended_threshold != null ? (
                    <Pill tone="default">
                      thr {m.recommended_threshold.toFixed(2)}
                    </Pill>
                  ) : null}
                  {onnxTestResults[m.path] ? (
                    onnxTestResults[m.path].ok ? (
                      <Pill tone="gold">
                        P(win) {(onnxTestResults[m.path].p_win ?? 0).toFixed(3)} ·{" "}
                        {onnxTestResults[m.path].latency_us ?? 0} µs
                      </Pill>
                    ) : (
                      <Pill tone="danger">
                        {onnxTestResults[m.path].error ?? "test failed"}
                      </Pill>
                    )
                  ) : null}
                  <button
                    type="button"
                    onClick={() => testOnnxMutation.mutate(m.path)}
                    disabled={testingOnnxPath === m.path}
                    className="rounded border border-border px-2.5 py-1 text-[11px] font-medium text-text-2 hover:text-text hover:border-text-3 disabled:opacity-40 transition-colors"
                  >
                    {testingOnnxPath === m.path ? "Testing…" : "Test model"}
                  </button>
                </div>
              </div>
            ))}
          </div>
        )}
      </Card>
    </div>
  );
}
