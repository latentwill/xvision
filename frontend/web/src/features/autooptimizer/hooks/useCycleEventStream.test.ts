import { act, renderHook } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { useCycleEventStream } from "./useCycleEventStream";

class Stream extends EventTarget {
  static current: Stream;
  constructor() {
    super();
    Stream.current = this;
  }
  close() {}
  send(type: string, cycle_id: string) {
    this.dispatchEvent(new MessageEvent("message", { data: JSON.stringify({ kind: type, data: { type, cycle_id } }) }));
  }
}

afterEach(() => vi.unstubAllGlobals());

it("keeps a long cycle active when its start falls outside the visible event history", () => {
  vi.stubGlobal("EventSource", Stream);
  const { result } = renderHook(() => useCycleEventStream());
  const stream = Stream.current;
  act(() => {
    stream.send("cycle_started", "long");
    for (let i = 0; i < 250; i++) stream.send("heartbeat", "long");
  });
  expect(result.current.isRunning).toBe(true);
  expect(result.current.activeCycleId).toBe("long");
  act(() => stream.send("cycle_finished", "long"));
  expect(result.current.isRunning).toBe(false);
});

it("does not claim a cached cycle is running after a disconnected interval", () => {
  vi.stubGlobal("EventSource", Stream);
  const { result, unmount } = renderHook(() => useCycleEventStream());
  act(() => Stream.current.send("cycle_started", "previous"));
  expect(result.current.isRunning).toBe(true);
  unmount();
  const next = renderHook(() => useCycleEventStream());
  expect(next.result.current.activeCycleId).toBeNull();
  expect(next.result.current.isRunning).toBe(false);
});
