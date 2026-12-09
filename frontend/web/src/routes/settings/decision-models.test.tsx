import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";

import { SettingsDecisionModelsRoute } from "./decision-models";
import type { DecisionModelsSnapshot } from "@/api/settings";

vi.mock("@/api/settings", async () => {
  const actual = await vi.importActual<typeof import("@/api/settings")>(
    "@/api/settings",
  );
  return {
    ...actual,
    getDecisionModels: vi.fn(),
    updateDecisionModels: vi.fn(),
    testVertexDecisionModel: vi.fn(),
  };
});

const settingsApi = await import("@/api/settings");

function snapshot(
  overrides: Partial<DecisionModelsSnapshot> = {},
): DecisionModelsSnapshot {
  return {
    config: {
      enabled: true,
      default_backend: "onnx_meta_model",
      default_threshold: 0.52,
      default_sizing_curve: "quarter_kelly",
      onnx_models_dir: "models/meta",
      vertex_ai: {
        enabled: true,
        gcp_project: "gen-lang-client-0394571659",
        location: "global",
        gcp_account: "edkenne@gmail.com",
        model: "google/gemini-3.8-flash",
        use_cloud_credits_adc: true,
      },
    },
    vertex_auth: {
      available: true,
      source: "adc",
      detected_project: "gen-lang-client-0394571659",
      detected_account: "edkenne@gmail.com",
    },
    vertex_provider_registered: false,
    onnx_models: [
      {
        name: "btc_meta",
        path: "models/meta/btc_meta.onnx",
        strategy_id: "btc-trend",
        model_type: "lightgbm",
        feature_count: 10,
        embargo_hours: 48,
        oof_auc: 0.642,
        oof_brier: 0.21,
        recommended_threshold: 0.54,
        train_count: 320,
        trained_at: "2026-12-08T00:00:00Z",
      },
    ],
    onnx_models_dir: "models/meta",
    ...overrides,
  };
}

function renderRoute() {
  return render(
    <QueryClientProvider
      client={
        new QueryClient({
          defaultOptions: { queries: { retry: false } },
        })
      }
    >
      <SettingsDecisionModelsRoute />
    </QueryClientProvider>,
  );
}

beforeEach(() => {
  vi.mocked(settingsApi.getDecisionModels).mockResolvedValue(snapshot());
  vi.mocked(settingsApi.updateDecisionModels).mockResolvedValue(
    snapshot({ vertex_provider_registered: true }),
  );
  vi.mocked(settingsApi.testVertexDecisionModel).mockResolvedValue({
    ok: true,
    model: "google/gemini-3.8-flash",
    endpoint:
      "https://aiplatform.googleapis.com/v1/projects/gen-lang-client-0394571659/locations/global/endpoints/openapi",
    latency_ms: 142,
    auth_source: "adc",
    response_preview: '{"status":"ok"}',
    error: null,
  });
});

afterEach(() => {
  cleanup();
  vi.clearAllMocks();
});

describe("SettingsDecisionModelsRoute", () => {
  it("renders Vertex AI auth status and discovered ONNX meta-models", async () => {
    renderRoute();

    expect(
      await screen.findByText("Fast Decision Models"),
    ).toBeInTheDocument();
    expect(screen.getByText("ADC ready (adc)")).toBeInTheDocument();
    expect(screen.getByText("btc_meta")).toBeInTheDocument();
    expect(screen.getByText("48h embargo")).toBeInTheDocument();
    expect(screen.getByText("AUC 0.642")).toBeInTheDocument();
  });

  it("saves settings and runs Vertex AI probe", async () => {
    renderRoute();

    await screen.findByText("Fast Decision Models");

    fireEvent.click(
      screen.getByRole("button", { name: /Save & register vertex-ai provider/i }),
    );
    await waitFor(() => {
      expect(settingsApi.updateDecisionModels).toHaveBeenCalledWith(
        expect.objectContaining({
          register_vertex_provider: true,
          default_backend: "onnx_meta_model",
        }),
      );
    });

    fireEvent.click(screen.getByRole("button", { name: "Test Vertex AI" }));
    expect(
      await screen.findByText(/Vertex AI connected \(142 ms via adc\)/i),
    ).toBeInTheDocument();
  });
});
