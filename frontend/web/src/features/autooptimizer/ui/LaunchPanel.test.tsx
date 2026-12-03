import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { apiFetch } from "@/api/client";
import { listProviders } from "@/api/settings";
import { listStrategies } from "@/api/strategies";
import { LaunchPanel } from "./LaunchPanel";
import type * as ClientApiModule from "@/api/client";

vi.mock("@/api/client", async () => {
  const actual = await vi.importActual<typeof ClientApiModule>("@/api/client");
  return {
    ...actual,
    apiFetch: vi.fn(),
  };
});

vi.mock("@/api/settings", () => ({
  settingsKeys: { providers: () => ["settings", "providers"] },
  listProviders: vi.fn(),
}));

vi.mock("@/api/strategies", () => ({
  strategyKeys: { list: () => ["strategies", "list"] },
  listStrategies: vi.fn(),
}));

beforeEach(() => {
  vi.resetAllMocks();
  localStorage.clear();
  vi.mocked(apiFetch).mockImplementation((path: string) => {
    if (path === "/api/autooptimizer/run-defaults") {
      return Promise.resolve({
        mutator_provider: "anthropic",
        mutator_model: "claude-haiku-4-5",
        judge_provider: "anthropic",
        judge_model: "claude-haiku-4-5",
        config_path: "/tmp/xvn/autooptimizer.toml",
        config_exists: false,
        dspy_enabled: false,
        gepa_candidates: 3,
        gepa_generations: 2,
        gepa_real_eval: true,
      });
    }
    if (path === "/api/optimize/run") {
      return Promise.resolve({
        started: true,
        message: "Optimizer run started.",
      });
    }
    return Promise.resolve({});
  });
  vi.mocked(listStrategies).mockResolvedValue([
    {
      agent_id: "strategy-1",
      display_name: "Trend follower",
      template: "trend_follower",
      decision_cadence_minutes: 60,
    },
  ]);
  vi.mocked(listProviders).mockResolvedValue({
    providers: [
      {
        name: "anthropic",
        kind: "anthropic",
        base_url: "",
        api_key_env: "ANTHROPIC_API_KEY",
        api_key_set: true,
        synthetic: false,
        is_default: true,
        enabled_models: ["claude-sonnet-4-6"],
      },
    ],
    default_model: null,
  });
});

function renderLaunchPanel() {
  const client = new QueryClient({
    defaultOptions: {
      queries: { retry: false },
      mutations: { retry: false },
    },
  });
  return render(
    <QueryClientProvider client={client}>
      <LaunchPanel />
    </QueryClientProvider>,
  );
}

async function chooseStrategy(user: ReturnType<typeof userEvent.setup>, name: RegExp | string) {
  const optionName = typeof name === "string" ? new RegExp(name) : name;
  await user.click(screen.getByRole("button", { name: "Strategy" }));
  await user.click(await screen.findByRole("option", { name: optionName }));
}

describe("LaunchPanel", () => {
  it("renders the launch form with strategy picker and run button", async () => {
    renderLaunchPanel();

    expect(screen.getByText("Optimizer Run")).toBeInTheDocument();
    expect(await screen.findByLabelText("Strategy")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Run optimizer" })).toBeInTheDocument();
  });

  it("describes DSPy as requested, not disabled by the config or already compiled", async () => {
    renderLaunchPanel();
    expect(await screen.findByText(/GEPA configuration: 3 candidates, 2 generations/i))
      .toHaveTextContent(/launch requests DSPy prompt optimization.*real evaluation enabled/i);
  });

  it("searches parent strategies by id before launching", async () => {
    vi.mocked(listStrategies).mockResolvedValue([
      {
        agent_id: "strategy-1",
        display_name: "Trend follower",
        template: "trend_follower",
        decision_cadence_minutes: 60,
      },
      {
        agent_id: "strategy-2",
        display_name: "Mean reversion",
        template: "mean_reversion",
        decision_cadence_minutes: 60,
      },
    ]);
    const user = userEvent.setup();

    renderLaunchPanel();

    const picker = await screen.findByRole("button", { name: /strategy/i });
    await user.click(picker);
    await user.type(screen.getByRole("textbox", { name: /search strategy/i }), "strategy-2");
    await user.click(screen.getByRole("option", { name: /Mean reversion/i }));

    expect(screen.getByRole("button", { name: /strategy/i })).toHaveTextContent(
      "Mean reversion",
    );
  });

  it("launches an optimizer run through the dashboard API", async () => {
    const user = userEvent.setup();
    renderLaunchPanel();

    await chooseStrategy(user, "Trend follower");
    await user.click(screen.getByRole("button", { name: "Run optimizer" }));

    // Assert the POST happened against the canonical optimizer route with the
    // selected strategy. Avoid pinning every optional field (F28 added
    // budget/window, future flags will add more) — strategy_id + method are the
    // stable contract; an exact-body match silently rots on each new launch
    // option.
    await waitFor(() => {
      const call = vi
        .mocked(apiFetch)
        .mock.calls.find(([path]) => path === "/api/optimize/run");
      expect(call, "canonical optimizer launch POST was issued").toBeTruthy();
      const init = call![1] as { method?: string; body?: string };
      expect(init.method).toBe("POST");
      expect(JSON.parse(init.body ?? "{}")).toMatchObject({ strategy_id: "strategy-1" });
    });
  });

  it("hands cycle and session spend limits to the server in one launch", async () => {
    const user = userEvent.setup();
    renderLaunchPanel();
    await chooseStrategy(user, "Trend follower");
    await user.type(screen.getByLabelText("Maximum cycle count"), "2");
    await user.type(screen.getByLabelText("Total budget cap across all cycles"), "1.25");
    await user.click(screen.getByRole("button", { name: "Run optimizer" }));

    expect(await screen.findByRole("status", { name: "Optimizer launch" })).toHaveTextContent("Run accepted");
    const launches = vi.mocked(apiFetch).mock.calls.filter(([url]) => url === "/api/optimize/run");
    expect(launches).toHaveLength(1);
    expect(JSON.parse(String(launches[0]![1]?.body))).toMatchObject({
      strategy_id: "strategy-1", cycles: 2, budget_usd: 1.25,
    });
  });

  it.each([
    ["Maximum cycle count", "1.5"],
    ["Candidate experiments to generate per parent each cycle", "2.75"],
  ])("rejects a fractional %s instead of silently rounding down", async (label, value) => {
    const user = userEvent.setup();
    renderLaunchPanel();
    await chooseStrategy(user, "Trend follower");
    fireEvent.change(screen.getByLabelText(label), { target: { value } });
    await user.click(screen.getByRole("button", { name: "Run optimizer" }));
    expect(screen.getByRole("alert")).toHaveTextContent("whole number");
    expect(vi.mocked(apiFetch).mock.calls.some(([url]) => url === "/api/optimize/run")).toBe(false);
  });

  it("disables duplicate starts while pending and allows retry after rejection", async () => {
    const user = userEvent.setup();
    renderLaunchPanel();
    await chooseStrategy(user, "Trend follower");
    let reject!: (error: Error) => void;
    vi.mocked(apiFetch).mockImplementationOnce(() => new Promise((_, r) => { reject = r; }));
    await user.click(screen.getByRole("button", { name: "Run optimizer" }));
    expect(screen.getByRole("button", { name: "Starting…" })).toBeDisabled();
    reject(new Error("Workspace already locked"));
    expect(await screen.findByRole("alert")).toHaveTextContent("Workspace already locked");
    expect(screen.getByRole("button", { name: "Run optimizer" })).toBeEnabled();
  });

  it("retains saved overrides after a provider outage and unlocks launch on retry", async () => {
    localStorage.setItem("autooptimizer_mutator_provider", "anthropic");
    localStorage.setItem("autooptimizer_mutator_model", "claude-sonnet-4-6");
    vi.mocked(listProviders).mockRejectedValueOnce(new Error("Provider catalog unavailable"));
    const user = userEvent.setup();
    renderLaunchPanel();
    await chooseStrategy(user, "Trend follower");
    expect(await screen.findByRole("alert")).toHaveTextContent("Could not load provider models");
    expect(screen.getByRole("button", { name: "Run optimizer" })).toBeDisabled();
    expect(localStorage.getItem("autooptimizer_mutator_model")).toBe("claude-sonnet-4-6");
    await user.click(screen.getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(screen.getByRole("button", { name: "Run optimizer" })).toBeEnabled());
    await user.click(screen.getByRole("button", { name: "Run optimizer" }));
    const request = vi.mocked(apiFetch).mock.calls.find(([url]) => url === "/api/optimize/run");
    expect(JSON.parse(String(request?.[1]?.body))).toMatchObject({
      mutator_provider: "anthropic", mutator_model: "claude-sonnet-4-6",
    });
  });

  it("lists no-auth provider models in optimizer writer and reviewer pickers", async () => {
    vi.mocked(listProviders).mockResolvedValue({
      providers: [
        {
          name: "ollama",
          kind: "ollama",
          base_url: "http://localhost:11434",
          api_key_env: "",
          api_key_set: false,
          synthetic: false,
          is_default: false,
          enabled_models: ["llama3.2:latest", "qwen2.5-coder:7b"],
        },
      ],
      default_model: null,
    });

    const user = userEvent.setup();
    renderLaunchPanel();

    // Each override is a Signal dropdown; open them one at a time and confirm
    // the no-auth model is listed. (option names carry a trailing kind label.)
    const writer = await screen.findByLabelText("Experiment writer model override");
    await user.click(writer);
    expect(
      await screen.findByRole("option", { name: /qwen2\.5-coder:7b/ }),
    ).toBeInTheDocument();
    await user.click(writer); // close before opening the next

    const reviewer = screen.getByLabelText("Reviewer model override");
    await user.click(reviewer);
    expect(
      await screen.findByRole("option", { name: /qwen2\.5-coder:7b/ }),
    ).toBeInTheDocument();
    await user.click(reviewer);

    expect(screen.getByText(/No override uses built-in fallback/)).toBeInTheDocument();
    expect(screen.getByText(/No override reviews with built-in fallback/)).toBeInTheDocument();
  });

  it("launches with the visible optimizer model overrides", async () => {
    const user = userEvent.setup();
    vi.mocked(listProviders).mockResolvedValue({
      providers: [
        {
          name: "ollama",
          kind: "ollama",
          base_url: "http://localhost:11434",
          api_key_env: "",
          api_key_set: false,
          synthetic: false,
          is_default: false,
          enabled_models: ["qwen2.5-coder:7b"],
        },
      ],
      default_model: null,
    });
    renderLaunchPanel();

    await chooseStrategy(user, "Trend follower");
    // The model overrides are Signal dropdowns: open, then click the option.
    const writer = screen.getByLabelText("Experiment writer model override");
    await user.click(writer);
    await user.click(await screen.findByRole("option", { name: /qwen2\.5-coder:7b/ }));
    const reviewer = screen.getByLabelText("Reviewer model override");
    await user.click(reviewer);
    await user.click(await screen.findByRole("option", { name: /qwen2\.5-coder:7b/ }));
    await user.click(screen.getByRole("button", { name: "Run optimizer" }));

    await waitFor(() => {
      const call = vi
        .mocked(apiFetch)
        .mock.calls.find(([path]) => path === "/api/optimize/run");
      expect(call, "canonical optimizer launch POST was issued").toBeTruthy();
      const init = call![1] as { body?: string };
      expect(JSON.parse(init?.body ?? "{}")).toMatchObject({
        strategy_id: "strategy-1",
        mutator_provider: "ollama",
        mutator_model: "qwen2.5-coder:7b",
        judge_provider: "ollama",
        judge_model: "qwen2.5-coder:7b",
      });
    });
  });

  it("does not launch with stale stored optimizer model overrides absent from the picker", async () => {
    localStorage.setItem("autooptimizer_mutator_provider", "openrouter");
    localStorage.setItem("autooptimizer_mutator_model", "old/model");
    localStorage.setItem("autooptimizer_judge_provider", "openrouter");
    localStorage.setItem("autooptimizer_judge_model", "old/judge");
    const user = userEvent.setup();
    vi.mocked(listProviders).mockResolvedValue({
      providers: [
        {
          name: "ollama",
          kind: "ollama",
          base_url: "http://localhost:11434",
          api_key_env: "",
          api_key_set: false,
          synthetic: false,
          is_default: false,
          enabled_models: ["qwen2.5-coder:7b"],
        },
      ],
      default_model: null,
    });
    renderLaunchPanel();

    await chooseStrategy(user, "Trend follower");
    await waitFor(() => {
      expect(localStorage.getItem("autooptimizer_mutator_provider")).toBeNull();
      expect(localStorage.getItem("autooptimizer_mutator_model")).toBeNull();
      expect(localStorage.getItem("autooptimizer_judge_provider")).toBeNull();
      expect(localStorage.getItem("autooptimizer_judge_model")).toBeNull();
    });
    await user.click(screen.getByRole("button", { name: "Run optimizer" }));

    await waitFor(() => {
      const call = vi
        .mocked(apiFetch)
        .mock.calls.find(([path]) => path === "/api/optimize/run");
      expect(call, "canonical optimizer launch POST was issued").toBeTruthy();
      const init = call![1] as { body?: string };
      expect(JSON.parse(init?.body ?? "{}")).toMatchObject({
        strategy_id: "strategy-1",
        mutator_provider: null,
        mutator_model: null,
        judge_provider: null,
        judge_model: null,
      });
    });
  });
});
