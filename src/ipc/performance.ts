import { invoke } from "@tauri-apps/api/core";

export const metrics = ["cpu", "memory", "gpu", "network"] as const;
export type Metric = (typeof metrics)[number];
export interface PerformanceSnapshot {
  cpu: number | null;
  memoryUsed: number | null;
  memoryTotal: number | null;
  gpu: number | null;
  adapter: string | null;
  received: number | null;
  sent: number | null;
  processes: { pid: number; name: string; value: number }[];
}

export interface SampleRequest {
  session: string;
  metric: Metric;
  panel: boolean;
}

export const performanceSnapshot = (request: SampleRequest) =>
  invoke<PerformanceSnapshot>("performance_snapshot", { ...request });
export const openTaskManager = () => invoke<void>("open_task_manager");
