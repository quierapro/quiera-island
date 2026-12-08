import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { PerformanceSnapshot, SampleRequest } from "../../ipc/performance";
import { targetFor } from "../../island/geometry";
import { initialState, reduce, surfaceOf, TIMER_ACTIVITY, type IslandEvent } from "../../machine/island-machine";
import { chartPath, idlePinSize, missingLabel, processMissingLabel } from "./PerformanceView";
import { createMonitor } from "./store";

const snapshot: PerformanceSnapshot = {
  cpu: 32, memoryUsed: 100, memoryTotal: 500, gpu: null, adapter: null,
  received: 250, sent: 50, processes: [],
};

const firstRateSnapshot: PerformanceSnapshot = {
  cpu: null, memoryUsed: 100, memoryTotal: 500, gpu: null, adapter: null,
  received: null, sent: null, processes: [],
};

describe("performance sampling", () => {
  beforeEach(() => { vi.useFakeTimers(); });
  afterEach(() => { vi.useRealTimers(); });

  it("collects only on demand and asks for a single metric while pinned", async () => {
    const collect = vi.fn(async (_request: SampleRequest) => snapshot);
    const store = createMonitor(collect);
    await vi.advanceTimersByTimeAsync(5_000);
    expect(collect).not.toHaveBeenCalled();
    const stop = store.watch("network", false);
    await vi.advanceTimersByTimeAsync(4_000);
    expect(collect).toHaveBeenCalledTimes(3);
    expect(collect.mock.calls.every(([r]) => r.metric === "network" && !r.panel)).toBe(true);
    stop();
    await vi.advanceTimersByTimeAsync(5_000);
    expect(collect).toHaveBeenCalledTimes(3);
  });

  it("serializes demand changes and discards obsolete replies", async () => {
    let finish!: (s: PerformanceSnapshot) => void;
    const collect = vi.fn((_request: SampleRequest) => new Promise<PerformanceSnapshot>(resolve => { finish = resolve; }));
    const store = createMonitor(collect);
    const old = store.watch("memory", false);
    const stop = store.watch("cpu", true);
    old();
    await vi.advanceTimersByTimeAsync(9_000);
    expect(collect).toHaveBeenCalledTimes(1);
    finish(snapshot);
    await vi.advanceTimersByTimeAsync(0);
    expect(store.get().latest).toBeNull();
    expect(collect.mock.calls[1][0]).toMatchObject({ metric: "cpu", panel: true });
    finish(snapshot);
    await vi.advanceTimersByTimeAsync(0);
    expect(store.get().history).toHaveLength(1);
    stop();
  });

  it("keeps panel history continuous across selections and identifies the units of late process rows", async () => {
    let finish!: (s: PerformanceSnapshot) => void;
    const collect = vi.fn((_request: SampleRequest) => new Promise<PerformanceSnapshot>(resolve => { finish = resolve; }));
    const store = createMonitor(collect);
    const stop = store.watch("cpu", true);
    store.select("memory");
    finish(snapshot);
    await vi.advanceTimersByTimeAsync(1_000);
    expect(store.get().processMetric).toBe("cpu");
    expect(collect.mock.calls[1][0]).toEqual({ ...collect.mock.calls[0][0], metric: "memory" });
    finish(snapshot);
    await vi.advanceTimersByTimeAsync(0);
    expect(store.get().processMetric).toBe("memory");
    expect(chartPath(store.get().history, "cpu", Date.now(), 100).match(/M/g)).toHaveLength(1);
    stop();
  });

  it("shows collecting for rates on first observation and when switching back to CPU processes", async () => {
    const replies = [firstRateSnapshot, snapshot, snapshot, snapshot, snapshot];
    const collect = vi.fn(async () => replies.shift() ?? snapshot);
    const store = createMonitor(collect);
    const stop = store.watch("cpu", true);

    await vi.advanceTimersByTimeAsync(0);
    expect(missingLabel(store.get(), "Collecting…", "Unavailable")).toBe("Collecting…");
    expect(processMissingLabel(store.get(), "cpu", "Collecting…", "Unavailable")).toBe("Collecting…");

    await vi.advanceTimersByTimeAsync(1_000);
    expect(missingLabel(store.get(), "Collecting…", "Unavailable")).toBe("Unavailable");
    expect(processMissingLabel(store.get(), "cpu", "Collecting…", "Unavailable")).toBe("Unavailable");

    store.select("memory");
    expect(processMissingLabel(store.get(), "memory", "Collecting…", "Unavailable")).toBe("Collecting…");
    await vi.advanceTimersByTimeAsync(1_000);
    expect(processMissingLabel(store.get(), "memory", "Collecting…", "Unavailable")).toBe("Unavailable");

    store.select("cpu");
    expect(processMissingLabel(store.get(), "cpu", "Collecting…", "Unavailable")).toBe("Collecting…");
    await vi.advanceTimersByTimeAsync(1_000);
    // First CPU poll after switching back only establishes the process baseline.
    expect(processMissingLabel(store.get(), "cpu", "Collecting…", "Unavailable")).toBe("Collecting…");
    await vi.advanceTimersByTimeAsync(1_000);
    expect(processMissingLabel(store.get(), "cpu", "Collecting…", "Unavailable")).toBe("Unavailable");
    stop();
  });

  it("resets the sampling session across a sleep gap and draws a graph gap", async () => {
    const collect = vi.fn(async (_request: SampleRequest) => snapshot);
    const store = createMonitor(collect);
    const stop = store.watch("cpu", true);
    await vi.advanceTimersByTimeAsync(0);
    const firstSession = collect.mock.calls[0]?.[0].session;

    // Simulate wall-clock jump (sleep/resume) before the next scheduled poll fires.
    vi.setSystemTime(Date.now() + 10_000);
    await vi.advanceTimersByTimeAsync(1_000);
    const resumedSession = collect.mock.calls[1]?.[0].session;
    expect(firstSession).toBeTruthy();
    expect(resumedSession).toBeTruthy();
    expect(resumedSession).not.toBe(firstSession);
    expect(chartPath(store.get().history, "cpu", Date.now(), 100).match(/M/g)).toHaveLength(2);
    stop();
  });

  it("resumes with a fresh session and draws a gap, then expires old observations", async () => {
    const store = createMonitor(async () => snapshot);
    store.watch("cpu", true)();
    await vi.advanceTimersByTimeAsync(0);
    const pause = store.watch("cpu", true);
    await vi.advanceTimersByTimeAsync(1_000);
    pause();
    await vi.advanceTimersByTimeAsync(4_000);
    const stop = store.watch("cpu", true);
    await vi.advanceTimersByTimeAsync(0);
    const history = store.get().history;
    expect(history).toHaveLength(3);
    expect(chartPath(history, "cpu", Date.now(), 100).match(/M/g)).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(61_000);
    expect(store.get().history[0].at).toBeGreaterThanOrEqual(Date.now() - 60_000);
    stop();
  });
});

describe("idle pin precedence and geometry", () => {
  beforeEach(() => { vi.useFakeTimers(); });
  afterEach(() => { vi.useRealTimers(); });

  it("reserves wider idle pills for memory and network than for percent metrics", () => {
    const base = targetFor("idle", false).width;
    expect(idlePinSize("cpu")[0]).toBeGreaterThan(base);
    expect(idlePinSize("gpu")[0]).toBe(idlePinSize("cpu")[0]);
    expect(idlePinSize("memory")[0]).toBeGreaterThan(idlePinSize("cpu")[0]);
    expect(idlePinSize("network")[0]).toBeGreaterThan(idlePinSize("memory")[0]);
  });

  it("removes the idle pin and releases sampling when a timer, media activity, or fullscreen takes over", async () => {
    const collect = vi.fn(async () => snapshot);
    const store = createMonitor(collect);

    const run = (...events: IslandEvent[]) => events.reduce(reduce, initialState);
    const syncPin = (state: typeof initialState, stop: (() => void) | null) => {
      const shown = surfaceOf(state) === "idle";
      if (shown && !stop) return store.watch("cpu", false);
      if (!shown && stop) {
        stop();
        return null;
      }
      return stop;
    };

    let stop = syncPin(initialState, null);
    await vi.advanceTimersByTimeAsync(0);
    expect(collect).toHaveBeenCalledTimes(1);

    for (const suppressingEvent of [
      { type: "activity.set", activity: { id: TIMER_ACTIVITY, priority: 20 } } as const,
      { type: "activity.set", activity: { id: "media", priority: 10 } } as const,
      { type: "visibility", visible: false } as const,
    ]) {
      const state = run(suppressingEvent);
      expect(surfaceOf(state)).not.toBe("idle");
      stop = syncPin(state, stop);
      const callsBefore = collect.mock.calls.length;
      await vi.advanceTimersByTimeAsync(6_000);
      expect(collect).toHaveBeenCalledTimes(callsBefore);
      // Returning to idle resumes sampling.
      stop = syncPin(initialState, stop);
      await vi.advanceTimersByTimeAsync(0);
      expect(collect).toHaveBeenCalledTimes(callsBefore + 1);
    }
    stop?.();
  });
});
