import { performanceSnapshot, type Metric, type PerformanceSnapshot, type SampleRequest } from "../../ipc/performance";

export const HISTORY_MS = 60_000;
export interface Sample {
  at: number;
  session: string;
  snapshot: PerformanceSnapshot;
}
export interface MonitorState {
  history: Sample[];
  latest: PerformanceSnapshot | null;
  processMetric: Metric | null;
  processObservations: number;
  observations: number;
  failed: boolean;
}

export function createMonitor(collect = performanceSnapshot) {
  let state: MonitorState = { history: [], latest: null, processMetric: null, processObservations: 0, observations: 0, failed: false };
  const listeners = new Set<() => void>();
  let demand: SampleRequest | null = null;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let running = false;
  let lastStart = 0;

  function publish(next: MonitorState) {
    state = next;
    listeners.forEach(listener => listener());
  }
  function reset() {
    clearTimeout(timer);
    lastStart = 0;
    publish({ history: state.history.filter(s => s.at >= Date.now() - HISTORY_MS), latest: null, processMetric: null, processObservations: 0, observations: 0, failed: false });
  }
  async function poll() {
    if (!demand || running) return;
    running = true;
    const now = Date.now();
    if (lastStart && (now - lastStart > 5_000 || now < lastStart)) {
      demand.session = crypto.randomUUID();
      reset();
    }
    lastStart = now;
    const request = demand;
    const metric = request.metric;
    try {
      const snapshot = await collect({ ...request });
      if (request !== demand) return;
      const at = Date.now();
      if (at - now > 5_000 || at < now) {
        request.session = crypto.randomUUID();
        reset();
        return;
      }
      const history = state.history.filter(s => s.at >= at - HISTORY_MS && s.at <= at);
      history.push({ at, session: request.session, snapshot });
      const processMetric = request.panel && (metric === "cpu" || metric === "memory") ? metric : null;
      const processObservations =
        processMetric === null
          ? 0
          : state.processMetric === processMetric
            ? state.processObservations + 1
            : 1;
      publish({ history, latest: snapshot, processMetric, processObservations, observations: state.observations + 1, failed: false });
    } catch {
      if (request === demand) {
        request.session = crypto.randomUUID();
        publish({ ...state, history: state.history.filter(s => s.at >= Date.now() - HISTORY_MS), latest: null, processMetric: null, processObservations: 0, observations: 0, failed: true });
      }
    } finally {
      running = false;
      if (request !== demand) void poll();
      else timer = setTimeout(poll, request.panel ? 1_000 : 2_000);
    }
  }
  return {
    get: () => state,
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => { listeners.delete(listener); };
    },
    select(metric: Metric) {
      if (demand?.panel) demand.metric = metric;
    },
    watch(metric: Metric, panel: boolean) {
      const request = { metric, panel, session: crypto.randomUUID() };
      demand = request;
      reset();
      void poll();
      return () => {
        if (demand === request) {
          demand = null;
          reset();
        }
      };
    },
  };
}

export const monitor = createMonitor();
