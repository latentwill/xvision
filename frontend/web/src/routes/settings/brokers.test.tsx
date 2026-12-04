import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { MemoryRouter } from "react-router-dom";

import { SettingsBrokersRoute } from "./index";
import * as settingsApi from "@/api/settings";
import type { BrokerEntry, BrokersReport } from "@/api/types.gen";

// `<ResponsiveListCard>`/viewport hooks read `window.matchMedia`; jsdom lacks
// it. Install a desktop stub (same pattern as providers.test.tsx).
function stubMatchMediaDesktop() {
  Object.defineProperty(window, "matchMedia", {
    configurable: true,
    writable: true,
    value: (query: string) => ({
      matches: query.includes("min-width: 1280px"),
      media: query,
      onchange: null,
      addEventListener: () => {},
      removeEventListener: () => {},
      addListener: () => {},
      removeListener: () => {},
      dispatchEvent: () => false,
    }),
  });
}

vi.mock("@/api/settings", async () => {
  const actual =
    await vi.importActual<typeof import("@/api/settings")>("@/api/settings");
  return {
    ...actual,
    getBrokers: vi.fn(),
    setAsterCredentials: vi.fn(),
    clearAsterCredentials: vi.fn(),
    testAsterConnection: vi.fn(),
    setDegenArenaCredentials: vi.fn(),
    setByrealSpotCredentials: vi.fn(),
    clearDegenArenaCredentials: vi.fn(),
    clearByrealSpotCredentials: vi.fn(),
  };
});

function broker(overrides: Partial<BrokerEntry> = {}): BrokerEntry {
  return {
    name: "Alpaca",
    kind: "alpaca",
    credentials: [],
    configured: false,
    stored: false,
    stored_key_id_suffix: null,
    base_url: null,
    note: null,
    ...overrides,
  };
}

function mockBrokers(
  degenOverrides: Partial<BrokerEntry> = {},
  byrealSpotOverrides: Partial<BrokerEntry> = {},
  asterOverrides: Partial<BrokerEntry> = {},
) {
  const report: BrokersReport = {
    alpaca: broker({ name: "Alpaca", kind: "alpaca" }),
    orderly: broker({ name: "Orderly Network", kind: "orderly" }),
    byreal: broker({ name: "Byreal", kind: "byreal" }),
    byreal_spot: broker({
      name: "Byreal Spot",
      kind: "byreal_spot",
      note: "Solana spot trading (curated SPL + xStocks).",
      ...byrealSpotOverrides,
    }),
    degen_arena: broker({
      name: "Degen Arena",
      kind: "degen_arena",
      note: "Virtuals Degen Arena (Hyperliquid perps).",
      ...degenOverrides,
    }),
    hyperliquid: broker({ name: "Hyperliquid", kind: "hyperliquid" }),
    aster: broker({ name: "Aster", kind: "aster", ...asterOverrides }),
  };
  vi.mocked(settingsApi.getBrokers).mockResolvedValue(report);
}

function renderRoute() {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  return render(
    <MemoryRouter>
      <QueryClientProvider client={client}>
        <SettingsBrokersRoute />
      </QueryClientProvider>
    </MemoryRouter>,
  );
}

const VALID_KEY = `0x${"a".repeat(64)}`;
const VALID_ADDR = `0x${"b".repeat(40)}`;

describe("AsterBrokerCard", () => {
  beforeEach(() => {
    stubMatchMediaDesktop();
    vi.clearAllMocks();
  });
  afterEach(cleanup);

  it("validates the wallet and master address before saving network and URL", async () => {
    mockBrokers();
    renderRoute();
    const key = await screen.findByLabelText("Trade-only Aster API wallet private key");
    const form = within(key.closest("form")!);
    const save = form.getByRole("button", { name: "Save" });
    fireEvent.click(save);
    expect(await screen.findByRole("alert")).toHaveTextContent("0x + 64 hex");
    fireEvent.change(key, { target: { value: VALID_KEY } });
    fireEvent.click(save);
    expect(screen.getByRole("alert")).toHaveTextContent("0x + 40 hex");
    expect(settingsApi.setAsterCredentials).not.toHaveBeenCalled();
    fireEvent.change(form.getByLabelText("Master account address"), { target: { value: VALID_ADDR } });
    fireEvent.click(form.getByLabelText("Aster network"));
    fireEvent.click(screen.getByRole("option", { name: "mainnet" }));
    fireEvent.change(form.getByLabelText(/Custom base URL/), { target: { value: "https://example.test" } });
    fireEvent.click(save);
    await waitFor(() => expect(settingsApi.setAsterCredentials).toHaveBeenCalledWith({
      api_key: VALID_KEY, account_address: VALID_ADDR, network: "mainnet", base_url: "https://example.test",
    }));
  });

  it("requires a fresh signing-network choice when replacing an Aster wallet", async () => {
    const endpoint = "https://perps.example.test";
    mockBrokers({}, {}, { stored: true, configured: true, base_url: endpoint });
    renderRoute();
    const card = within(await screen.findByRole("region", { name: "Aster" }));
    fireEvent.click(card.getByRole("button", { name: /edit replacement/i }));
    expect(card.getByLabelText(/Custom base URL/)).toHaveValue(endpoint);
    fireEvent.change(card.getByLabelText(/private key/i), { target: { value: VALID_KEY } });
    fireEvent.change(card.getByLabelText("Master account address"), { target: { value: VALID_ADDR } });
    fireEvent.click(card.getByRole("button", { name: "Save replacement" }));
    expect(card.getByRole("alert")).toHaveTextContent("Select the signing network");
    expect(settingsApi.setAsterCredentials).not.toHaveBeenCalled();
    fireEvent.click(card.getByLabelText("Aster network"));
    fireEvent.click(screen.getByRole("option", { name: "mainnet" }));
    fireEvent.click(card.getByRole("button", { name: "Save replacement" }));
    await waitFor(() => expect(settingsApi.setAsterCredentials).toHaveBeenCalledWith({
      api_key: VALID_KEY, account_address: VALID_ADDR, network: "mainnet", base_url: endpoint,
    }));
  });

  it("reports zero equity and gives an actionable warning for Hedge Mode", async () => {
    mockBrokers({}, {}, { configured: true, stored: true, stored_key_id_suffix: "cafe" });
    vi.mocked(settingsApi.testAsterConnection)
      .mockResolvedValueOnce({ ok: true, equity: 0, latency_ms: 7, error: null })
      .mockResolvedValueOnce({ ok: false, equity: null, latency_ms: 9, error: "-4061" });
    renderRoute();
    const card = within(await screen.findByRole("region", { name: "Aster" }));
    const probe = card.getByRole("button", { name: /test connection/i });
    fireEvent.click(probe);
    expect(await card.findByText(/Connected · 7ms · equity \$0/)).toBeInTheDocument();
    fireEvent.click(probe);
    expect(await card.findByText(/Hedge Mode detected.*Switch to One-Way Mode/)).toBeInTheDocument();
    fireEvent.click(card.getByRole("button", { name: /edit replacement/i }));
    expect(card.getByLabelText(/private key/i)).toHaveValue("");
    fireEvent.click(card.getByRole("button", { name: "Cancel" }));
    fireEvent.click(card.getByRole("button", { name: "clear" }));
    await waitFor(() => expect(settingsApi.clearAsterCredentials).toHaveBeenCalledOnce());
  });
});

describe("DegenArenaBrokerCard", () => {
  beforeEach(() => {
    stubMatchMediaDesktop();
    vi.clearAllMocks();
  });
  afterEach(() => cleanup());

  it("renders a Degen Arena card with the key entry form when not configured", async () => {
    mockBrokers();
    renderRoute();

    expect(await screen.findByText("Degen Arena")).toBeInTheDocument();
    // The form fields that were previously absent from Settings entirely.
    expect(screen.getByLabelText("Trade-only HL API key")).toBeInTheDocument();
    expect(screen.getByLabelText("Account address")).toBeInTheDocument();
    expect(screen.getByLabelText("Network")).toBeInTheDocument();
  });

  it("saves valid credentials to the deploy route", async () => {
    mockBrokers();
    vi.mocked(settingsApi.setDegenArenaCredentials).mockResolvedValue({
      ok: true,
      stored_key_suffix: "aaaa",
      network: "testnet",
    });
    renderRoute();
    await screen.findByText("Degen Arena");

    const keyInput = screen.getByLabelText("Trade-only HL API key");
    fireEvent.change(keyInput, { target: { value: VALID_KEY } });
    fireEvent.change(screen.getByLabelText("Account address"), {
      target: { value: VALID_ADDR },
    });
    // Scope to the Degen Arena form — the Alpaca/Byreal cards also render "Save".
    const form = keyInput.closest("form") as HTMLFormElement;
    fireEvent.click(within(form).getByRole("button", { name: /^Save$/ }));

    await waitFor(() =>
      expect(vi.mocked(settingsApi.setDegenArenaCredentials)).toHaveBeenCalledWith(
        { apiKey: VALID_KEY, accountAddress: VALID_ADDR, network: "testnet" },
      ),
    );
  });

  it("rejects a malformed key inline without calling the API", async () => {
    mockBrokers();
    renderRoute();
    await screen.findByText("Degen Arena");

    const keyInput = screen.getByLabelText("Trade-only HL API key");
    fireEvent.change(keyInput, { target: { value: "not-a-key" } });
    fireEvent.change(screen.getByLabelText("Account address"), {
      target: { value: VALID_ADDR },
    });
    const form = keyInput.closest("form") as HTMLFormElement;
    fireEvent.click(within(form).getByRole("button", { name: /^Save$/ }));

    expect(await screen.findByText(/0x \+ 64 hex/)).toBeInTheDocument();
    expect(
      vi.mocked(settingsApi.setDegenArenaCredentials),
    ).not.toHaveBeenCalled();
  });

  it("shows the stored suffix and clears when configured", async () => {
    mockBrokers({
      configured: true,
      stored: true,
      stored_key_id_suffix: "9f3c",
      base_url: "testnet",
    });
    vi.mocked(settingsApi.clearDegenArenaCredentials).mockResolvedValue();
    renderRoute();
    await screen.findByText("Degen Arena");

    expect(screen.getByText(/9f3c/)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: /clear/i }));

    await waitFor(() =>
      expect(
        vi.mocked(settingsApi.clearDegenArenaCredentials),
      ).toHaveBeenCalled(),
    );
  });
});

describe("ByrealSpotBrokerCard", () => {
  beforeEach(() => {
    stubMatchMediaDesktop();
    vi.clearAllMocks();
  });
  afterEach(() => cleanup());

  it("renders a Byreal Spot card with the key entry form when not configured", async () => {
    mockBrokers();
    renderRoute();

    expect(await screen.findByText("Byreal Spot")).toBeInTheDocument();
    const keyInput = screen.getByLabelText("Trading-only agent key");
    const form = keyInput.closest("form") as HTMLFormElement;
    expect(within(form).getByText("Network")).toBeInTheDocument();
  });

  it("saves valid credentials to the byreal-spot route", async () => {
    mockBrokers();
    vi.mocked(settingsApi.setByrealSpotCredentials).mockResolvedValue({
      stored: true,
      stored_key_id_suffix: "cafe",
      network: "testnet",
    });
    renderRoute();
    await screen.findByText("Byreal Spot");

    const keyInput = screen.getByLabelText("Trading-only agent key");
    fireEvent.change(keyInput, { target: { value: "spot-key-abc123" } });
    const form = keyInput.closest("form") as HTMLFormElement;
    fireEvent.click(within(form).getByRole("button", { name: /^Save$/ }));

    await waitFor(() =>
      expect(vi.mocked(settingsApi.setByrealSpotCredentials)).toHaveBeenCalledWith(
        { private_key: "spot-key-abc123", network: "testnet" },
      ),
    );
  });

  it("shows the stored suffix and clears when configured", async () => {
    mockBrokers(
      {},
      {
        configured: true,
        stored: true,
        stored_key_id_suffix: "9f3c",
        base_url: "testnet",
      },
    );
    vi.mocked(settingsApi.clearByrealSpotCredentials).mockResolvedValue();
    renderRoute();
    await screen.findByText("Byreal Spot");

    expect(screen.getByText(/9f3c/)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: /clear/i }));

    await waitFor(() =>
      expect(
        vi.mocked(settingsApi.clearByrealSpotCredentials),
      ).toHaveBeenCalled(),
    );
  });
});
