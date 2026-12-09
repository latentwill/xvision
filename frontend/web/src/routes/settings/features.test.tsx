import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { MemoryRouter } from "react-router-dom";

import { SettingsFeaturesRoute } from "./features";
import type { FeatureFlagsSnapshot } from "@/api/features";

vi.mock("@/api/features", async () => {
  const actual = await vi.importActual<typeof import("@/api/features")>("@/api/features");
  return {
    ...actual,
    getFeatureFlags: vi.fn(),
    updateFeatureFlags: vi.fn(),
  };
});

const featuresApi = await import("@/api/features");

function makeSnap(overrides: Partial<FeatureFlagsSnapshot> = {}): FeatureFlagsSnapshot {
  return {
    flags: {
      regime_router: true,
      decoupled_exit_engine: true,
      execution_policy: true,
    },
    configured: {
      regime_router: true,
      decoupled_exit_engine: true,
      execution_policy: true,
    },
    env_overrides: {
      regime_router: false,
      decoupled_exit_engine: false,
      execution_policy: false,
    },
    ...overrides,
  };
}

function renderWithClient() {
  const qc = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  return render(
    <MemoryRouter>
      <QueryClientProvider client={qc}>
        <SettingsFeaturesRoute />
      </QueryClientProvider>
    </MemoryRouter>,
  );
}

describe("SettingsFeaturesRoute", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });
  afterEach(() => {
    cleanup();
  });

  it("renders all three feature flags and persists toggle updates", async () => {
    vi.mocked(featuresApi.getFeatureFlags).mockResolvedValue(makeSnap());
    vi.mocked(featuresApi.updateFeatureFlags).mockResolvedValue(
      makeSnap({
        flags: {
          regime_router: false,
          decoupled_exit_engine: true,
          execution_policy: true,
        },
        configured: {
          regime_router: false,
          decoupled_exit_engine: true,
          execution_policy: true,
        },
      }),
    );

    renderWithClient();

    const checkbox = await screen.findByLabelText(
      "5-Component Regime Router (Portfolio Layer)",
    );
    expect((checkbox as HTMLInputElement).checked).toBe(true);

    fireEvent.click(checkbox);
    const saveBtn = screen.getByRole("button", { name: "Save flags" });
    fireEvent.click(saveBtn);

    await waitFor(() =>
      expect(featuresApi.updateFeatureFlags).toHaveBeenCalledWith({
        regime_router: false,
        decoupled_exit_engine: true,
        execution_policy: true,
      }),
    );
    expect(await screen.findByText("Feature flags saved.")).toBeTruthy();
  });
});
