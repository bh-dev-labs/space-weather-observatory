/** Application state and the single shared time selection.
 *
 *  One selected time and one interval are shared by every view (spec §5).
 *  Live monitoring time is deliberately *not* part of the selection: moving
 *  the crosshair inspects history and never retargets the alert detector. */
import type { AlertView, Dashboard, Lesson, ProductStatus, Settings, SourceEntry, SunImage } from "./types";

export type ViewName = "observatory" | "aurora" | "learn" | "sources";

export interface Selection {
  /** Epoch milliseconds. */
  time: number;
  /** True once the user clicks or uses the keyboard; false while following now. */
  pinned: boolean;
}

export type SunPassband = "aia193" | "aia304";

/** One passband's loaded sequence, for the play/pause filmstrip in Sources.
 *  Playback never starts on its own — `playing` is only ever set true by an
 *  explicit user click, so this never becomes ambient motion. */
export interface SunSequenceState {
  frames: SunImage[];
  index: number;
  playing: boolean;
  loading: boolean;
  error: string | null;
}

export interface AppState {
  view: ViewName;
  dashboard: Dashboard | null;
  alert: AlertView | null;
  settings: Settings | null;
  sources: SourceEntry[];
  lessons: Lesson[];
  sunImages: SunImage[];
  imageryError: string | null;
  sunSequences: Partial<Record<SunPassband, SunSequenceState>>;
  selection: Selection;
  /** Displayed interval, epoch milliseconds. */
  range: { start: number; end: number };
  /** Paused means "stop following now"; acquisition continues in the backend. */
  paused: boolean;
  reducedMotion: boolean;
  sideCollapsed: boolean;
  sideWidth: number;
  meaningCollapsed: boolean;
  /** Series key shown in the detail panel. */
  focusSeries: string | null;
  activeLesson: { id: string; step: number } | null;
  error: string | null;
}

export const INTERVAL_PRESETS: { label: string; ms: number }[] = [
  { label: "1 h", ms: 3600_000 },
  { label: "6 h", ms: 6 * 3600_000 },
  { label: "24 h", ms: 24 * 3600_000 },
  { label: "3 d", ms: 3 * 86_400_000 },
  { label: "7 d", ms: 7 * 86_400_000 },
];

export function initialState(): AppState {
  const now = Date.now();
  return {
    view: "observatory",
    dashboard: null,
    alert: null,
    settings: null,
    sources: [],
    lessons: [],
    sunImages: [],
    imageryError: null,
    sunSequences: {},
    selection: { time: now, pinned: false },
    range: { start: now - 6 * 3600_000, end: now },
    paused: false,
    reducedMotion: window.matchMedia("(prefers-reduced-motion: reduce)").matches,
    sideCollapsed: false,
    sideWidth: 340,
    meaningCollapsed: false,
    focusSeries: null,
    activeLesson: null,
    error: null,
  };
}

type Listener = (state: AppState) => void;

export class Store {
  private state: AppState = initialState();
  private listeners: Listener[] = [];

  get(): AppState {
    return this.state;
  }

  set(patch: Partial<AppState>): void {
    this.state = { ...this.state, ...patch };
    for (const l of this.listeners) l(this.state);
  }

  /** Update state without notifying listeners (no full re-render). For a
   *  high-frequency change (e.g. an animation tick) where the caller patches
   *  the affected DOM directly instead — a full render() tears down and
   *  rebuilds every element, which visibly flashes when done every frame. */
  setSilently(patch: Partial<AppState>): void {
    this.state = { ...this.state, ...patch };
  }

  subscribe(listener: Listener): void {
    this.listeners.push(listener);
  }
}

/** The dataset's own "now": the newest *instantaneous* observation.
 *
 *  Interval-valued series such as Kp are excluded deliberately. A Kp interval
 *  is stamped with its start, and the interval containing the present moment
 *  begins in the past — but a forecast interval begins in the future, and
 *  taking a maximum across them would place "now" ahead of any real
 *  measurement. The result is also capped at the assembly time so the dataset
 *  clock can never run ahead of the snapshot it came from. */
export function datasetNow(state: Pick<AppState, "dashboard">): number {
  const d = state.dashboard;
  if (!d) return Date.now();
  return datasetNowFor(d);
}

/** Memoised per Dashboard object: a render asks for the dataset clock several
 *  times (readings, statuses, timeline, detail, banner) and each poll hands
 *  over a fresh object, so identity is the natural cache key. The value
 *  depends only on the dashboard's own contents, never on the wall clock. */
const datasetNowCache = new WeakMap<Dashboard, number>();

export function datasetNowFor(d: Dashboard): number {
  const cached = datasetNowCache.get(d);
  if (cached !== undefined) return cached;
  const value = computeDatasetNow(d);
  datasetNowCache.set(d, value);
  return value;
}

/** The uncached computation; exported for tests. */
export function computeDatasetNow(d: Dashboard): number {
  const assembled = new Date(d.assembled_at).getTime();
  let latest = 0;
  for (const series of Object.values(d.series)) {
    for (let i = series.samples.length - 1; i >= 0; i--) {
      const s = series.samples[i]!;
      if (s.time_precision !== "instant") break;
      if (s.value === null || s.quality === "missing") continue;
      latest = Math.max(latest, new Date(s.time).getTime());
      break;
    }
  }
  if (!latest) return assembled;
  return Math.min(latest, assembled);
}

/** The parts of an assembled dashboard that depend on the backend's wall clock
 *  rather than on the payload bytes: freshness statuses, bulletin status and
 *  validity, and which Kp intervals have started. */
export function wallClockDependentDiffer(a: Dashboard, b: Dashboard): boolean {
  if (statusesDiffer(a.statuses, b.statuses)) return true;
  if (a.kp.length !== b.kp.length) return true;
  if (a.bulletins.length !== b.bulletins.length) return true;
  for (let i = 0; i < a.bulletins.length; i++) {
    const x = a.bulletins[i]!;
    const y = b.bulletins[i]!;
    if (x.status !== y.status || x.valid_to !== y.valid_to || x.serial !== y.serial) return true;
  }
  return false;
}

function statusesDiffer(a: ProductStatus[], b: ProductStatus[]): boolean {
  if (a.length !== b.length) return true;
  for (let i = 0; i < a.length; i++) {
    const x = a[i]!;
    const y = b[i]!;
    if (x.product !== y.product || x.state !== y.state || x.message !== y.message ||
      x.last_success !== y.last_success || x.last_sample_time !== y.last_sample_time) return true;
  }
  return false;
}

/** Products whose freshness the backend judges by when they were last fetched
 *  rather than by their newest item. That item can be days old on a healthy
 *  feed (the latest bulletin, a forecast issue, last month's sunspot number)
 *  or years ahead (the end of the solar-cycle prediction), so its age says
 *  nothing about whether the feed is working. */
const FETCH_TIMED_PRODUCTS: ReadonlySet<string> = new Set([
  "alerts",
  "noaa_scales",
  "three_day_forecast",
  "three_day_geomag_forecast",
  "goes_instrument_sources",
  "solar_cycle_observed",
  "solar_cycle_predicted",
]);

/** Which instant a status row's age is measured from, and against which clock.
 *
 *  Sample-timed products age their newest sample against the dataset clock,
 *  like every reading. Fetch-timed products age the last successful fetch
 *  against the time the dashboard was assembled: a fetch happens on the wall
 *  clock, which runs ahead of the newest sample, so against the dataset clock
 *  a healthy fetch would read "in the future". In demo and replay the
 *  assembly time is the dataset's own, so those ages stay frozen too. */
export function statusAgeBasis(
  s: ProductStatus,
  datasetNowMs: number,
  assembledAt: string,
): { time: string | undefined; now: Date } {
  if (!FETCH_TIMED_PRODUCTS.has(s.product)) {
    return { time: s.last_sample_time ?? s.last_success, now: new Date(datasetNowMs) };
  }
  const time = s.last_success ?? s.last_sample_time;
  // A fetch that completed while the dashboard was being assembled is "just
  // now", not a future event, so the clock never sits behind the fetch.
  const instants = [new Date(assembledAt).getTime(), time ? new Date(time).getTime() : NaN]
    .filter((t) => Number.isFinite(t));
  return { time, now: new Date(instants.length ? Math.max(...instants) : datasetNowMs) };
}

/** Motion is reduced when either the operating system asks for it or the
 *  user forced it in settings; neither can switch the other off. */
export function effectiveReducedMotion(
  osPrefers: boolean,
  settings: Pick<Settings, "force_reduced_motion"> | null,
): boolean {
  return osPrefers || settings?.force_reduced_motion === true;
}

/** Whether the periodic refresh of "current" sun imagery should act now. Only
 *  live mode has current imagery, and a new set re-renders the Sources view,
 *  which would interrupt a sequence the user is playing. */
export function shouldRefreshSunImages(state: Pick<AppState, "dashboard" | "sunSequences">): boolean {
  if (state.dashboard?.mode !== "live") return false;
  return !Object.values(state.sunSequences).some((seq) => seq?.playing);
}
