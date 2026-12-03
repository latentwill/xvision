import { afterEach, describe, expect, it, vi } from "vitest";
import { apiFetch } from "./client";

vi.mock("@/stores/auth", () => ({ getSessionToken: () => "session-fixture" }));
afterEach(() => vi.unstubAllGlobals());

describe("mutation headers", () => {
  it.each([
    { custom: new Headers({ "X-Request-Tag": "test" }), authorization: "Bearer session-fixture" },
    { custom: { Authorization: "Bearer explicit-fixture" }, authorization: "Bearer explicit-fixture" },
  ])("merges caller headers with the JSON default and session fallback", async ({ custom, authorization }) => {
    const fetch = vi.fn<typeof globalThis.fetch>().mockResolvedValue(new Response(null, { status: 204 }));
    vi.stubGlobal("fetch", fetch);
    await apiFetch("/api/settings", { method: "PATCH", headers: custom });
    const headers = new Headers(fetch.mock.calls[0][1]?.headers);
    expect(headers.get("authorization")).toBe(authorization);
    expect(headers.get("content-type")).toBe("application/json");
    if (custom instanceof Headers) expect(headers.get("x-request-tag")).toBe("test");
  });
});
