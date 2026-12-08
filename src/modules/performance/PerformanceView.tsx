import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import { useIsPresent } from "motion/react";
import { localeOf, useLang, useT, type Lang } from "../../i18n";
import { metrics, openTaskManager, type Metric, type PerformanceSnapshot } from "../../ipc/performance";
import type { Size } from "../../island/geometry";
import { updateSettings, useSettings } from "../../settings/store";
import { HISTORY_MS, monitor, type MonitorState, type Sample } from "./store";
import "./performance.css";

/** Compact idle island size reserving width for the clock and changing digits. */
export function idlePinSize(metric: Metric): Size {
  if (metric === "network") return [256, 34, 17];
  if (metric === "memory") return [236, 34, 17];
  return [204, 34, 17];
}

export function missingLabel(
  state: Pick<MonitorState, "failed" | "observations">,
  collecting: string,
  unavailable: string,
) {
  return state.failed || state.observations > 1 ? unavailable : collecting;
}

export function processMissingLabel(
  state: Pick<MonitorState, "failed" | "processMetric" | "processObservations">,
  metric: "cpu" | "memory",
  collecting: string,
  unavailable: string,
) {
  if (state.failed) return unavailable;
  const needed = metric === "cpu" ? 2 : 1;
  return state.processMetric === metric && state.processObservations >= needed ? unavailable : collecting;
}

function useMonitor(metric: Metric, panel: boolean, active: boolean) {
  const present = useIsPresent();
  const selected = useRef(metric);
  const pin = panel ? null : metric;
  useEffect(() => {
    selected.current = metric;
    if (panel && active && present) monitor.select(metric);
  }, [metric, panel, active, present]);
  useEffect(() => {
    if (active && present) return monitor.watch(pin ?? selected.current, panel);
  }, [pin, panel, active, present]);
  return useSyncExternalStore(monitor.subscribe, monitor.get);
}

function bytes(value: number, lang: Lang, rate = false) {
  const units = lang === "fr" ? ["o", "Kio", "Mio", "Gio", "Tio"] : ["B", "KiB", "MiB", "GiB", "TiB"];
  const index = Math.min(4, Math.floor(Math.log(Math.max(1, value)) / Math.log(1024)));
  const amount = (value / 1024 ** index).toLocaleString(localeOf(lang), { maximumFractionDigits: index ? 1 : 0 });
  return `${amount} ${units[index]}${rate ? "/s" : ""}`;
}

function reading(s: PerformanceSnapshot | null, metric: Metric, lang: Lang, missing: string) {
  if (!s) return missing;
  if (metric === "network") return s.received == null ? missing : "↓ " + bytes(s.received, lang, true);
  if (metric === "memory") return s.memoryUsed == null ? missing : bytes(s.memoryUsed, lang);
  const value = s[metric];
  return value == null ? missing : Math.round(value).toLocaleString(localeOf(lang), { style: "unit", unit: "percent" });
}

type Series = Metric | "sent";
function point(s: PerformanceSnapshot, key: Series) {
  if (key === "network") return s.received;
  if (key === "memory") return s.memoryUsed == null || !s.memoryTotal ? null : 100 * s.memoryUsed / s.memoryTotal;
  return s[key];
}

export function chartPath(history: Sample[], key: Series, end: number, max: number) {
  let previous = "";
  const path: string[] = [];
  for (const { at, snapshot, session } of history) {
    const value = point(snapshot, key);
    if (value === null || at < end - HISTORY_MS) {
      previous = "";
      continue;
    }
    const x = 400 * (1 - (end - at) / HISTORY_MS);
    const y = 39 - 38 * Math.min(1, Math.max(0, value / max));
    path.push(`${session === previous ? "L" : "M"}${x.toFixed(1)} ${y.toFixed(1)}`);
    // A short stroke also makes an isolated first observation visible.
    if (session !== previous) path.push("h-0.1");
    previous = session;
  }
  return path.join(" ");
}

function History({ history, metric }: { history: Sample[]; metric: Metric }) {
  const end = Math.max(Date.now(), history.at(-1)?.at ?? 0);
  const max = metric === "network" ? Math.max(1, ...history.flatMap(({ snapshot: s }) => [s.received ?? 0, s.sent ?? 0])) : 100;
  return <svg className="perf-chart" viewBox="0 0 400 40" preserveAspectRatio="none" aria-hidden="true">
    <path className="perf-grid" d="M0 1H400 M0 20H400 M0 39H400" />
    <path d={chartPath(history, metric, end, max)} />
    {metric === "network" && <path className="perf-sent" d={chartPath(history, "sent", end, max)} />}
  </svg>;
}

export function PerformanceView({ active = true }: { active?: boolean }) {
  const [metric, select] = useState<Metric>("cpu");
  const state = useMonitor(metric, true, active);
  const t = useT().performance;
  const lang = useLang();
  const [error, setError] = useState<"openFailed" | "pinFailed" | null>(null);
  const pinned = useSettings().performance.pin === metric;
  const s = state.latest;
  const missing = missingLabel(state, t.collecting, t.unavailable);
  const detail = reading(s, metric, lang, missing);
  const resourceButtons = useRef<(HTMLButtonElement | null)[]>([]);

  function onResourceKeyDown(event: React.KeyboardEvent<HTMLButtonElement>, index: number) {
    const step = event.key === "ArrowRight" ? 1 : event.key === "ArrowLeft" ? -1 : 0;
    if (!step) return;
    event.preventDefault();
    const next = (index + step + metrics.length) % metrics.length;
    select(metrics[next]);
    resourceButtons.current[next]?.focus();
  }

  function togglePin() {
    setError(null);
    updateSettings(old => ({ ...old, performance: { ...old.performance, pin: pinned ? null : metric } })).catch(() => setError("pinFailed"));
  }

  return <section className="perf" onClick={event => event.stopPropagation()}>
    <div className="perf-resources">
      {metrics.map((key, index) => <button
        key={key}
        ref={el => { resourceButtons.current[index] = el; }}
        className="perf-resource"
        aria-pressed={key === metric}
        onClick={() => select(key)}
        onKeyDown={event => onResourceKeyDown(event, index)}
      >
        <span>{t[key]}</span><strong>{reading(s, key, lang, "—")}</strong>
      </button>)}
    </div>
    <div className="perf-head"><strong>{metric === "gpu" && s?.adapter ? s.adapter : t[metric]}</strong><small>{t.history}</small></div>
    <div className="perf-readings">
      {metric === "network" ? <>
        <span>{t.receive} ↓ {s?.received == null ? missing : bytes(s.received, lang, true)}</span>
        <span>{t.send} ↑ {s?.sent == null ? missing : bytes(s.sent, lang, true)}</span>
      </> : <span>{detail}{metric === "memory" && s?.memoryTotal != null && " / " + bytes(s.memoryTotal, lang)}</span>}
    </div>
    <History metric={metric} history={state.history} />
    {(metric === "cpu" || metric === "memory") && <div className="perf-processes">
      <strong>{t.processes}</strong>
      {state.processMetric === metric && s?.processes.length ? <ol>{s.processes.slice(0, 3).map(p => <li key={p.pid}>
        <span title={p.name}>{p.name}</span>
        <span>{metric === "memory" ? bytes(p.value, lang) : p.value.toLocaleString(localeOf(lang), { style: "unit", unit: "percent", maximumFractionDigits: 1 })}</span>
      </li>)}</ol> : <small>{processMissingLabel(state, metric, t.collecting, t.unavailable)}</small>}
    </div>}
    <div className="perf-actions">
      <button aria-pressed={pinned} onClick={togglePin}>{pinned ? t.unpin : t.pin}</button>
      <button title={t.openTaskManager} onClick={() => { setError(null); openTaskManager().catch(() => setError("openFailed")); }}>{t.taskManager} ↗</button>
    </div>
    {error && <small role="status">{t[error]}</small>}
  </section>;
}

export function PerformancePin({ metric, active = true }: { metric: Metric; active?: boolean }) {
  const state = useMonitor(metric, false, active);
  const t = useT().performance;
  const lang = useLang();
  const value = reading(state.latest, metric, lang, "—");
  return <span className="perf-pin" title={metric === "network" ? t.receive : t[metric]}><span>{t[metric]}</span> {value}</span>;
}
