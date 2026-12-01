/** Application shell: navigation, layout, the shared time selection, and the
 *  refresh loop. Uses the entire desktop content area — there is no fixed-width
 *  centred wrapper anywhere in this application (spec §6). */
import "./styles.css";
import { openAlertExplanation, openAlertSettings, renderAlertBanner, setShowDismissed } from "./alertBanner";
import { renderAuroraView } from "./aurora";
import { ChartStack, renderChartExport, renderChartExportSvg } from "./chart";
import { announce, button, clear, el } from "./dom";
import { fmtUtc, localLabel } from "./format";
import * as ipc from "./ipc";
import { renderLearnView } from "./learn";
import { buildPanels, renderMeaning, renderReadings, renderSidePanel, renderTimeline } from "./observatory";
import { initUiScale, uiScale } from "./scale";
import { openGeneralSettings } from "./settingsDialog";
import { renderSourcesView } from "./sources";
import {
  datasetNow, effectiveReducedMotion, shouldRefreshSunImages, Store, type SunPassband, type ViewName,
  wallClockDependentDiffer,
} from "./state";
import type { Lesson, SunImage } from "./types";
import { resolveSeriesKey, SERIES } from "./types";
import { replayIndex, replayTimeLabel } from "./replay";

const store = new Store();
let chart: ChartStack | null = null;
let chartCanvas: HTMLCanvasElement | null = null;
let imageryRequest = 0;
// render() rebuilds the whole DOM tree from scratch on every state change
// (dashboard poll, sequence-playback tick, etc.), including the scrollable
// view container — a fresh element always starts scrolled to the top. Track
// the previous view's scroll position across renders so an unrelated state
// change (e.g. a playing sun-image sequence ticking every 900ms) never
// yanks the reader back to the top of a long view like Sources.
let lastRenderedView: ViewName | null = null;
let lastViewScrollTop = 0;

const root = document.getElementById("app");
if (!root) throw new Error("application root missing");

// --- Reduced motion -------------------------------------------------------------
// One mechanism implements it: the `reduced-motion` class on <body>, which the
// stylesheet uses to collapse every transition and animation (the same rule it
// applies for the OS preference on its own). The chart draws on a canvas with
// no transitions, so it has nothing to switch off.

const reducedMotionQuery = window.matchMedia("(prefers-reduced-motion: reduce)");

/** Recompute the effective value from the OS preference and the saved setting,
 *  and apply it. Called at boot, when the OS preference changes and when
 *  settings are saved. */
function syncReducedMotion(): void {
  const reducedMotion = effectiveReducedMotion(reducedMotionQuery.matches, store.get().settings);
  if (reducedMotion !== store.get().reducedMotion) store.set({ reducedMotion });
  document.body.classList.toggle("reduced-motion", reducedMotion);
}

// --- Rendering ----------------------------------------------------------------

function render(): void {
  const state = store.get();
  const previousScrollView = root!.querySelector<HTMLElement>(".view-scroll");
  const preservedScrollTop = lastRenderedView === state.view ? (previousScrollView?.scrollTop ?? lastViewScrollTop) : 0;

  document.body.classList.toggle("reduced-motion", state.reducedMotion);
  chart?.destroy();
  chart = null;
  chartCanvas = null;
  clear(root!);
  root!.setAttribute("aria-busy", state.dashboard ? "false" : "true");

  root!.append(renderHeader());
  root!.append(renderAlertBanner(state.alert, state.dashboard, {
    onDismiss: (id) => {
      void ipc.acknowledgeEpisode(id).then(refreshAlert);
    },
    onConfigure: () => {
      if (state.settings) openAlertSettings(state.settings, (saved) => {
        store.set({ settings: saved });
        void refreshAlert();
      });
    },
    onExplain: () => {
      if (state.settings) openAlertExplanation(state.settings.alert);
    },
    onShowDismissed: () => render(),
  }, new Date(datasetNow(state))));

  if (state.view === "observatory") {
    root!.append(renderReadings(state));
    root!.append(renderWorkspace());
    root!.append(renderTimeline(state, timelineCallbacks));
  } else {
    const container = el("div", { class: "view-scroll", style: "min-height:0;overflow:auto;grid-row:span 3" });
    if (state.view === "aurora") container.append(renderAuroraView(state));
    if (state.view === "learn") container.append(renderLearnView(state, {
      onStartLesson: startLesson,
      onLessonStep: applyLessonStep,
      onResetLesson: resetLesson,
      onNavigate: navigate,
    }));
    if (state.view === "sources") container.append(renderSourcesView(state, {
      onLoadSequence: loadSunSequence,
      onTogglePlayback: toggleSunSequence,
      onStepFrame: stepSunSequence,
    }));
    root!.append(container);
    container.scrollTop = preservedScrollTop;
  }

  root!.append(renderFooter());
  if (state.error) {
    root!.append(el("div", { class: "app-error", role: "alert" }, state.error));
  }

  lastRenderedView = state.view;
  lastViewScrollTop = preservedScrollTop;
}

function renderHeader(): HTMLElement {
  const state = store.get();
  const nav = el("nav", { class: "nav", "aria-label": "Main views" });
  const views: [ViewName, string][] = [
    ["observatory", "Observatory"],
    ["aurora", "Aurora"],
    ["learn", "Learn"],
    ["sources", "Sources"],
  ];
  for (const [id, label] of views) {
    const b = button(label, () => navigate(id), "");
    if (state.view === id) b.setAttribute("aria-current", "page");
    nav.append(b);
  }

  const mode = state.dashboard?.mode ?? "live";
  const modeBadge = el("span", { class: `mode-badge ${mode}` }, mode === "live" ? "Live" : mode === "demo" ? "Demonstration" : "Replay");

  const right = el("div", { class: "header-right" },
    modeBadge,
    renderDisplayedTime(),
    mode === "live"
      ? button("Demonstration dataset", () => void enterDemo(), "ghost")
      : button("Return to live", () => void exitReplay(), "primary"),
    button("Saved snapshots", () => void openReplayPicker(), "ghost"),
    button("Refresh", () => void refreshAll(), "ghost"),
    button("Settings", openSettings, "ghost"),
  );

  return el("header", { class: "app-header" },
    el("div", { class: "brand" }, "Space Weather Observatory",
      el("span", { class: "tagline" }, "Follow the Sun. Understand its influence.")),
    nav,
    right,
  );
}

/** The selected time in the header: UTC first, then the configured zone when
 *  that is not UTC. */
function renderDisplayedTime(): HTMLElement {
  const state = store.get();
  const iso = new Date(state.selection.time).toISOString();
  const local = localLabel(iso, state.settings?.display_time_zone, true);
  return el("span", { class: "displayed-time" }, fmtUtc(iso, true),
    local ? el("span", { class: "local-time" }, ` · ${local}`) : null);
}

function openSettings(): void {
  const settings = store.get().settings;
  if (!settings) return;
  openGeneralSettings(settings, (saved) => {
    store.set({ settings: saved });
    syncReducedMotion();
    // Every time label and the motion class depend on what was just saved.
    render();
  });
}

function renderWorkspace(): HTMLElement {
  const state = store.get();
  const workspace = el("div", {
    class: `workspace${state.sideCollapsed ? " side-collapsed" : ""}`,
    style: `--side-width:${state.sideWidth}`,
  });

  const centre = el("div", { class: "centre-stack" });
  centre.append(renderMeaning(state, () => {
    store.set({ meaningCollapsed: !store.get().meaningCollapsed });
    render();
  }));

  const charts = el("div", { class: "charts" });
  chartCanvas = el("canvas", {
    tabindex: "0",
    role: "application",
    "aria-label": "Synchronized scientific charts. Use arrow keys to move the selected time, plus and minus to zoom, Escape to unpin.",
  }) as HTMLCanvasElement;
  charts.append(chartCanvas);
  centre.append(charts);

  const splitter = el("div", {
    class: "splitter",
    role: "separator",
    tabindex: "0",
    "aria-orientation": "vertical",
    "aria-label": "Resize the side panel",
    "aria-valuenow": String(state.sideWidth),
  });
  attachSplitter(splitter);

  workspace.append(centre, splitter, renderSidePanel(state, chart, exportSelection, exportChart, exportChartSvg));
  workspace.addEventListener("series-change", (e) => {
    store.set({ focusSeries: (e as CustomEvent<string>).detail });
    render();
  });

  queueMicrotask(mountChart);
  return workspace;
}

function renderFooter(): HTMLElement {
  const state = store.get();
  const version = state.dashboard?.app_version ?? "0.1.0";
  const footer = el("footer", { class: "app-footer" });
  footer.append(el("span", {}, `Space Weather Observatory ${version}`));
  for (const [label, url] of [
    ["NOAA SWPC", "https://www.swpc.noaa.gov/"],
    ["Real-time solar wind", "https://www.spaceweather.gov/products/solar-wind"],
    ["GOES X-ray flux", "https://www.spaceweather.gov/products/goes-x-ray-flux"],
    ["Planetary K-index", "https://www.spaceweather.gov/products/planetary-k-index"],
    ["Aurora forecast", "https://www.spaceweather.gov/products/aurora-30-minute-forecast"],
    ["NOAA scales", "https://www.spaceweather.gov/noaa-scales-explanation"],
  ] as [string, string][]) {
    const a = el("a", { href: "#" }, label);
    a.addEventListener("click", (e) => { e.preventDefault(); void ipc.openExternal(url); });
    footer.append(a);
  }
  footer.append(el("span", {}, "Sun imagery: NASA/SDO via Helioviewer · Coastlines: Natural Earth"));
  footer.append(button("All sources", () => navigate("sources"), "ghost"));
  return footer;
}

// --- Chart wiring ---------------------------------------------------------------

function mountChart(): void {
  const state = store.get();
  if (!chartCanvas?.isConnected || !state.dashboard || state.view !== "observatory") return;
  chart?.destroy();
  chart = new ChartStack(chartCanvas);
  chart.setRange(state.range);
  chart.setSelection(state.selection);
  chart.setPanels(buildPanels(state.dashboard));
  chart.onSelectionChange((sel) => {
    // Inspecting history never retargets the live detector: this updates the
    // shared selection only.
    store.set({ selection: sel, paused: sel.pinned ? true : store.get().paused });
    renderSideOnly();
  });
  chart.onRangeChange((range) => {
    store.set({ range });
    renderSideOnly();
  });
}

const timelineCallbacks = {
  onRange: (range: { start: number; end: number }) => { store.set({ range }); chart?.setRange(range); renderSideOnly(); },
  onSelect: (time: number) => setSelection(time, true),
  onTogglePause: () => { store.set({ paused: !store.get().paused }); renderSideOnly(); },
  onReturnToNow: () => returnToNow(),
};

/** Re-render only the parts that depend on the selection, so moving the
 *  crosshair does not rebuild (or re-announce) the whole page. */
function renderSideOnly(): void {
  const state = store.get();
  const old = root!.querySelector(".side-panel");
  if (old) old.replaceWith(renderSidePanel(state, chart, exportSelection, exportChart, exportChartSvg));
  const timeline = root!.querySelector(".timeline");
  if (timeline) timeline.replaceWith(renderTimeline(state, timelineCallbacks));
  const displayed = root!.querySelector(".displayed-time");
  if (displayed) displayed.replaceWith(renderDisplayedTime());
}

function setSelection(time: number, pinned: boolean): void {
  store.set({ selection: { time, pinned }, paused: pinned ? true : store.get().paused });
  chart?.setSelection({ time, pinned });
  renderSideOnly();
}

function returnToNow(): void {
  const state = store.get();
  const now = datasetNow(state);
  const span = state.range.end - state.range.start;
  store.set({ selection: { time: now, pinned: false }, range: { start: now - span, end: now }, paused: false });
  chart?.setRange(store.get().range);
  chart?.setSelection(store.get().selection);
  render();
}

function attachSplitter(splitter: HTMLElement): void {
  let dragging = false;
  splitter.addEventListener("pointerdown", (e) => {
    dragging = true;
    splitter.setPointerCapture(e.pointerId);
  });
  splitter.addEventListener("pointermove", (e) => {
    if (!dragging) return;
    // Design units (see scale.ts), so the width survives a change of UI scale.
    const width = Math.round(Math.min(720, Math.max(240, (window.innerWidth - e.clientX) / uiScale())));
    store.set({ sideWidth: width });
    const workspace = root!.querySelector(".workspace") as HTMLElement | null;
    workspace?.style.setProperty("--side-width", String(width));
    chart?.scheduleRender();
  });
  splitter.addEventListener("pointerup", () => { dragging = false; });
  // Keyboard-operable splitter, plus collapse/expand.
  splitter.addEventListener("keydown", (e) => {
    const state = store.get();
    let width = state.sideWidth;
    if (e.key === "ArrowLeft") width = Math.min(720, width + 24);
    else if (e.key === "ArrowRight") width = Math.max(240, width - 24);
    else if (e.key === "Enter" || e.key === " ") {
      store.set({ sideCollapsed: !state.sideCollapsed });
      render();
      return;
    } else return;
    e.preventDefault();
    store.set({ sideWidth: width });
    render();
  });
}

// --- Data flow ------------------------------------------------------------------

async function refreshAll(): Promise<void> {
  try {
    const dashboard = await ipc.refresh();
    applyDashboard(dashboard);
  } catch (e) {
    store.set({ error: `Refresh failed: ${String(e)}` });
    render();
  }
}

function applyDashboard(dashboard: import("./types").Dashboard): void {
  const state = store.get();
  const previous = state.dashboard;
  const now = datasetNow({ dashboard });
  const span = state.range.end - state.range.start || 6 * 3600_000;
  const patch: Partial<import("./state").AppState> = { dashboard, error: null };
  if (!state.paused && !state.selection.pinned) {
    patch.selection = { time: now, pinned: false };
    patch.range = { start: now - span, end: now };
  }
  const selectionChanged = patch.selection !== undefined &&
    (patch.selection.time !== state.selection.time || patch.selection.pinned !== state.selection.pinned);
  const rangeChanged = patch.range !== undefined &&
    (patch.range.start !== state.range.start || patch.range.end !== state.range.end);

  // The page as rendered matches the state in the store only when the last
  // render was of this view and nothing has reported an error since.
  const viewRendered = lastRenderedView === state.view && state.error === null;

  if (viewRendered && previous && previous.snapshot_id === dashboard.snapshot_id && !selectionChanged && !rangeChanged) {
    // Same payloads as before: the series, scales and statements are identical,
    // and the dataset clock (which every age label is measured against) is
    // derived from them. What the backend judges against the wall clock can
    // still move: product freshness, a bulletin reaching its valid_to, a Kp
    // interval whose start the clock has just crossed. Re-render only then.
    store.setSilently(patch);
    if (wallClockDependentDiffer(previous, dashboard)) {
      if (state.view === "observatory" && chart && chartCanvas?.isConnected) patchObservatory();
      else render();
    }
    void refreshAlert();
    return;
  }

  store.set(patch);
  if (viewRendered && state.view === "observatory" && chart && chartCanvas?.isConnected) {
    patchObservatory();
  } else {
    render();
  }
  void refreshAlert();
}

/** A new snapshot in the view already on screen: feed the existing chart new
 *  panels and swap the data-bearing sections in place. The header, footer,
 *  canvas (with its listeners and ResizeObserver) and splitter survive; a
 *  change of view still goes through render(). */
function patchObservatory(): void {
  const state = store.get();
  const d = state.dashboard;
  if (!d || !chart) return;
  root!.setAttribute("aria-busy", "false");
  chart.setRange(state.range);
  chart.setSelection(state.selection);
  chart.setPanels(buildPanels(d));
  const readings = root!.querySelector(".readings");
  if (readings) readings.replaceWith(renderReadings(state));
  const meaning = root!.querySelector(".meaning-panel");
  if (meaning) {
    meaning.replaceWith(renderMeaning(state, () => {
      store.set({ meaningCollapsed: !store.get().meaningCollapsed });
      render();
    }));
  }
  const badge = root!.querySelector(".mode-badge");
  if (badge) {
    const mode = d.mode;
    badge.className = `mode-badge ${mode}`;
    badge.textContent = mode === "live" ? "Live" : mode === "demo" ? "Demonstration" : "Replay";
  }
  renderSideOnly();
}

async function refreshAlert(): Promise<void> {
  try {
    const alert = await ipc.evaluateAlert();
    store.set({ alert });
    const banner = root!.querySelector(".alert-banner");
    if (banner) {
      banner.replaceWith(renderAlertBanner(alert, store.get().dashboard, {
        onDismiss: (id) => { void ipc.acknowledgeEpisode(id).then(refreshAlert); },
        onConfigure: () => {
          const s = store.get().settings;
          if (s) openAlertSettings(s, (saved) => { store.set({ settings: saved }); void refreshAlert(); });
        },
        onExplain: () => {
          const s = store.get().settings;
          if (s) openAlertExplanation(s.alert);
        },
        onShowDismissed: () => render(),
      }, new Date(datasetNow(store.get()))));
    }
  } catch (e) {
    store.set({ error: `Alert evaluation failed: ${String(e)}` });
  }
}

async function openReplayPicker(): Promise<void> {
  const dialog = el("dialog", { "aria-label": "Replay saved snapshots" });
  const status = el("p", {}, "Loading saved snapshots…");
  const body = el("div", { class: "dialog-body" },
    el("h2", {}, "Replay saved snapshots"),
    el("p", {}, "Inspect what was retrieved at a saved time. Each product uses its latest retained snapshot at or before that time; missing products remain unavailable."), status);
  dialog.append(body, button("Close", () => dialog.close()));
  dialog.addEventListener("close", () => dialog.remove(), { once: true });
  document.body.append(dialog);
  dialog.showModal();
  try {
    const groups = await Promise.all(store.get().sources.map((s) => ipc.listSnapshots(s.product, 10_000)));
    if (!dialog.isConnected) return;
    const { times, snapshotsAt } = replayIndex(groups.flat());
    if (!times.length) { status.textContent = "No saved snapshots are available. The desktop application saves successfully retrieved products automatically."; return; }
    const select = el("select", { "aria-label": "Snapshot retrieval time" });
    const zone = store.get().settings?.display_time_zone;
    const pageSize = 200;
    let offset = 0;
    const update = () => { status.textContent = `${snapshotsAt(select.value).length} products available at this time.`; };
    const newer = button("Newer times", () => showPage(offset - pageSize));
    const older = button("Older times", () => showPage(offset + pageSize));
    function showPage(start: number): void {
      offset = start;
      select.replaceChildren();
      for (const time of times.slice(start, start + pageSize)) {
        const local = localLabel(time, zone, true);
        const utc = replayTimeLabel(time);
        select.append(el("option", { value: time }, local ? `${utc} · ${local}` : utc));
      }
      newer.disabled = start === 0;
      older.disabled = start + pageSize >= times.length;
      update();
    }
    select.addEventListener("change", update);
    body.append(select);
    if (times.length > pageSize) body.append(newer, older);
    showPage(0);
    const open = button("Open replay", () => {
      open.disabled = true;
      void ipc.enterReplay(snapshotsAt(select.value)).then((dashboard) => {
        imageryRequest++;
        store.set({ paused: true, activeLesson: null, sunImages: [], sunSequences: {}, imageryError: "Solar imagery is unavailable for this saved replay." });
        applyDashboardForced(dashboard);
        dialog.close();
      }).catch((e: unknown) => { status.textContent = `Could not open replay: ${String(e)}`; open.disabled = false; });
    }, "primary");
    body.append(open);
  } catch (e) { status.textContent = `Could not load snapshots: ${String(e)}`; }
}

async function enterDemo(): Promise<void> {
  setShowDismissed(false);
  const dashboard = await ipc.enterDemo();
  imageryRequest++;
  store.set({ paused: true, sunImages: [], sunSequences: {}, imageryError: "Solar imagery is unavailable for this frozen dataset." });
  applyDashboardForced(dashboard);
}

async function exitReplay(): Promise<void> {
  const dashboard = await ipc.exitReplay();
  store.set({ paused: false, activeLesson: null });
  applyDashboardForced(dashboard);
  loadSunImages();
}

function applyDashboardForced(dashboard: import("./types").Dashboard): void {
  const now = datasetNow({ ...store.get(), dashboard });
  store.set({
    dashboard,
    selection: { time: now, pinned: false },
    range: { start: now - 6 * 3600_000, end: now },
    error: null,
  });
  render();
  void refreshAlert();
}

function navigate(view: ViewName): void {
  store.set({ view });
  render();
}

// --- Lessons --------------------------------------------------------------------

async function startLesson(lesson: Lesson): Promise<void> {
  if (store.get().dashboard?.mode !== "demo") {
    await enterDemo();
  }
  store.set({ activeLesson: { id: lesson.id, step: 0 } });
  applyLessonStep(lesson, 0);
}

function applyLessonStep(lesson: Lesson, index: number): void {
  const step = lesson.steps[index];
  if (!step) return;
  store.set({ activeLesson: { id: lesson.id, step: index } });
  if (step.focus_series) store.set({ focusSeries: step.focus_series });
  if (step.select_time) {
    const t = new Date(step.select_time).getTime();
    store.set({ selection: { time: t, pinned: true }, range: { start: t - 3 * 3600_000, end: t + 3 * 3600_000 } });
  }
  const view = step.view === "aurora" ? "aurora" : step.view === "sources" ? "sources" : "observatory";
  store.set({ view: view as ViewName });
  render();
}

function resetLesson(): void {
  store.set({ activeLesson: null, view: "learn", focusSeries: null });
  void exitReplay();
}

// --- Export ---------------------------------------------------------------------

async function exportSelection(): Promise<void> {
  const state = store.get();
  if (!state.dashboard) return;
  const key = resolveSeriesKey(state.dashboard.series, state.focusSeries ?? SERIES.speed);
  try {
    const payload = await ipc.exportSeries(
      [key],
      new Date(state.range.start).toISOString(),
      new Date(state.range.end).toISOString(),
    );
    const saved = await ipc.saveThroughDialog(payload.suggested_basename, "csv", payload.csv);
    if (saved) announce(`Exported to ${saved}`);
  } catch (e) {
    store.set({ error: `Export failed: ${String(e)}` });
    render();
  }
}

async function exportChart(): Promise<void> {
  const state = store.get();
  if (!chart || !state.dashboard) return;
  const d = state.dashboard;
  const sources = Array.from(new Set(Object.values(d.series).map((s) => s.provenance.source_url)));
  const units = Array.from(new Set(Object.values(d.series).map((s) => `${s.label}: ${s.unit}${s.frame ? ` (${s.frame})` : ""}`)));
  const status = `${d.mode === "live" ? "live snapshot" : d.mode === "demo" ? "frozen demonstration dataset" : "replay"} ` +
    `${d.snapshot_id.slice(0, 12)} assembled ${d.assembled_at}; raw provider values; app ${d.app_version}`;
  try {
    const canvas = renderChartExport(chart, { title: "Space Weather Observatory — synchronized charts", sources, status, units });
    const saved = await ipc.savePngThroughDialog(`space-weather-charts-${new Date(state.range.end).toISOString().slice(0, 16).replace(/[:T]/g, "")}Z`, canvas.toDataURL("image/png"));
    if (saved) announce(`Chart exported to ${saved}`);
  } catch (e) {
    store.set({ error: `Chart export failed: ${String(e)}` });
    render();
  }
}

async function exportChartSvg(): Promise<void> {
  const state = store.get();
  if (!chart || !state.dashboard) return;
  const d = state.dashboard;
  const sources = Array.from(new Set(Object.values(d.series).map((s) => s.provenance.source_url)));
  const units = Array.from(new Set(Object.values(d.series).map((s) => `${s.label}: ${s.unit}${s.frame ? ` (${s.frame})` : ""}`)));
  const status = `${d.mode === "live" ? "live snapshot" : d.mode === "demo" ? "frozen demonstration dataset" : "replay"} ` +
    `${d.snapshot_id.slice(0, 12)} assembled ${d.assembled_at}; raw provider values; app ${d.app_version}`;
  try {
    const svg = renderChartExportSvg(chart, { title: "Space Weather Observatory — synchronized charts", sources, status, units });
    const saved = await ipc.saveThroughDialog(`space-weather-charts-${new Date(state.range.end).toISOString().slice(0, 16).replace(/[:T]/g, "")}Z`, "svg", svg);
    if (saved) announce(`Chart exported to ${saved}`);
  } catch (e) {
    store.set({ error: `Chart export failed: ${String(e)}` });
    render();
  }
}

function loadSunImages(): void {
  const request = ++imageryRequest;
  void ipc.getSunImages().then((sunImages) => {
    if (request !== imageryRequest || store.get().dashboard?.mode !== "live") return;
    store.set({ sunImages, imageryError: null }); render();
  }).catch((e: unknown) => {
    if (request !== imageryRequest || store.get().dashboard?.mode !== "live") return;
    store.set({ imageryError: `Solar imagery unavailable: ${String(e)}` }); render();
  });
}

// --- Sun-image sequence playback -------------------------------------------------
// Frames are fetched once per passband, at explicit past instants (never the
// live "latest" frame mid-sequence). Playback only ever starts from an
// explicit user click (see SunSequenceState), so it is never ambient motion
// that reduced-motion settings would need to suppress.

// 12 frames 2 hours apart spans 22 hours — the Sun's rotation (~27-day
// period) and active-region/coronal-hole evolution are essentially
// invisible over the 2.5 hours a tighter spacing gave; a near-day span
// makes real, visible change the point of pressing Play.
const SEQUENCE_FRAMES = 12;
const SEQUENCE_STEP_MINUTES = 120;
const SEQUENCE_TICK_MS = 900;
const SUN_IMAGE_REFRESH_MS = 10 * 60_000;

// Keeps every preloaded frame's decoded Image alive for the sequence's
// lifetime — an unreferenced off-screen Image is eligible for garbage
// collection, which can drop its decoded bitmap and defeat the point of
// preloading. Cleared/replaced whenever that passband's sequence reloads.
const preloadedFrames = new Map<SunPassband, HTMLImageElement[]>();

/** Force every frame's bitmap to be decoded once, off-screen, before
 *  playback can start. Swapping an `<img>`'s `src` to an already-decoded
 *  data URI paints on the next frame; swapping to one the browser hasn't
 *  decoded yet forces a synchronous decode on the animation tick, which is
 *  exactly the kind of main-thread stall that reads as a jump or stutter —
 *  reported specifically on Windows/WebView2, where image decode appears to
 *  be costlier mid-frame than on WebKit. */
async function preloadFrames(passband: SunPassband, frames: SunImage[]): Promise<void> {
  const images = frames.map((f) => {
    const probe = new Image();
    probe.src = f.data_uri;
    return probe;
  });
  preloadedFrames.set(passband, images);
  await Promise.all(images.map((probe) =>
    typeof probe.decode === "function" ? probe.decode().catch(() => {}) : Promise.resolve()));
}

function loadSunSequence(passband: SunPassband): void {
  const existing = store.get().sunSequences[passband];
  if (existing?.loading) return;
  store.set({
    sunSequences: {
      ...store.get().sunSequences,
      [passband]: { frames: [], index: 0, playing: false, loading: true, error: null },
    },
  });
  render();
  void ipc.getSunImageSequence(passband, SEQUENCE_FRAMES, SEQUENCE_STEP_MINUTES).then(async (frames) => {
    await preloadFrames(passband, frames);
    store.set({
      sunSequences: {
        ...store.get().sunSequences,
        [passband]: { frames, index: frames.length - 1, playing: false, loading: false, error: null },
      },
    });
    render();
  }).catch((e: unknown) => {
    store.set({
      sunSequences: {
        ...store.get().sunSequences,
        [passband]: { frames: [], index: 0, playing: false, loading: false, error: String(e) },
      },
    });
    render();
  });
}

function toggleSunSequence(passband: SunPassband): void {
  const seq = store.get().sunSequences[passband];
  if (!seq || seq.frames.length < 2) return;
  store.set({
    sunSequences: { ...store.get().sunSequences, [passband]: { ...seq, playing: !seq.playing } },
  });
  render();
}

function stepSunSequence(passband: SunPassband, delta: number): void {
  const seq = store.get().sunSequences[passband];
  if (!seq || seq.frames.length < 2) return;
  const index = (seq.index + delta + seq.frames.length) % seq.frames.length;
  store.set({
    sunSequences: { ...store.get().sunSequences, [passband]: { ...seq, index, playing: false } },
  });
  render();
}

/** One shared clock advances every currently-playing sequence; cheap to run
 *  continuously since it is a no-op whenever nothing is playing.
 *
 *  This patches the affected `<img>`/caption/counter elements in place
 *  (`setSilently` + direct DOM writes) instead of calling the normal
 *  render() pipeline. render() tears down and rebuilds the entire view on
 *  every call; doing that every 900ms visibly flashed the sun-image panel.
 *  Reusing the same elements and only swapping their content is what makes
 *  an image sequence read as an animation rather than a slideshow of
 *  full-page rebuilds. If the Sources view isn't showing (element not
 *  found), the state still advances silently and the next full render picks
 *  up the correct frame. */
function tickSunSequences(): void {
  const state = store.get();
  const seqs = state.sunSequences;
  let changed = false;
  const next: typeof seqs = { ...seqs };
  for (const key of Object.keys(seqs) as SunPassband[]) {
    const seq = seqs[key];
    if (seq?.playing && seq.frames.length > 1) {
      const index = (seq.index + 1) % seq.frames.length;
      next[key] = { ...seq, index };
      changed = true;
      patchSunFrameDom(key, seq.frames[index]!, index, seq.frames.length);
    }
  }
  if (changed) store.setSilently({ sunSequences: next });
}

function patchSunFrameDom(passband: SunPassband, frame: SunImage, index: number, total: number): void {
  const img = document.querySelector<HTMLImageElement>(`img[data-sun-frame-img="${passband}"]`);
  if (img && img.src !== frame.data_uri) {
    // A short opacity dip-and-recover (the element has a CSS opacity
    // transition set in sources.ts) reads as a soft dissolve between frames
    // rather than an instant pixel swap, without the cost of a real
    // dual-layer crossfade.
    img.style.opacity = "0.4";
    img.src = frame.data_uri;
    requestAnimationFrame(() => { img.style.opacity = "1"; });
  }
  const time = document.querySelector<HTMLElement>(`[data-sun-frame-time="${passband}"]`);
  if (time) time.textContent = fmtUtc(frame.acquired_at);
  const counter = document.querySelector<HTMLElement>(`[data-sun-frame-counter="${passband}"]`);
  if (counter) counter.textContent = `Frame ${index + 1} / ${total}`;
}

// --- Boot -----------------------------------------------------------------------

async function boot(): Promise<void> {
  // Grow the whole interface on large displays (see scale.ts). Canvases are drawn
  // at the scale in force, so a change of scale redraws the view; before the
  // first render there is nothing to redraw.
  initUiScale(() => {
    if (!document.querySelector(".boot")) render();
  });
  // `?view=aurora` etc. lets browser-preview screenshots open a view directly.
  const requested = new URLSearchParams(window.location.search).get("view");
  if (requested === "aurora" || requested === "learn" || requested === "sources") {
    store.set({ view: requested });
  }
  reducedMotionQuery.addEventListener("change", () => {
    syncReducedMotion();
    render();
  });

  // The backend announces each product as it lands; at startup that is what
  // fills the first screen, since the reads below usually run before the
  // backend has loaded its cache or fetched anything. Registered first so no
  // announcement is missed; bursts are coalesced into one read.
  let pending: number | undefined;
  await ipc.onDashboardUpdated(() => {
    window.clearTimeout(pending);
    pending = window.setTimeout(() => {
      const mode = store.get().dashboard?.mode;
      if (mode && mode !== "live") return;
      void ipc.getDashboard().then(applyDashboard).catch(() => {});
    }, 250);
  }).catch(() => {});

  try {
    const [dashboard, settings, sources, lessons] = await Promise.all([
      ipc.getDashboard(),
      ipc.getSettings(),
      ipc.getSources(),
      ipc.getLessons(),
    ]);
    store.set({ settings, sources, lessons });
    syncReducedMotion();
    applyDashboard(dashboard);
  } catch (e) {
    store.set({ error: `Could not start: ${String(e)}` });
    render();
  }

  // Imagery is fetched separately so a slow image never delays the dashboard.
  if (store.get().dashboard?.mode === "live") loadSunImages();

  // Poll the backend for updated state. The backend does the actual network
  // work on each product's own cadence; this only reads what it has.
  window.setInterval(() => {
    if (store.get().dashboard?.mode !== "live") return;
    void ipc.getDashboard().then(applyDashboard).catch(() => {});
  }, 60_000);

  // "Current" sun imagery goes stale in a window left open. Replay and demo
  // have no current imagery, and a new set re-renders the Sources view, so a
  // sequence the user is playing is left alone until the next tick.
  window.setInterval(() => {
    if (shouldRefreshSunImages(store.get())) loadSunImages();
  }, SUN_IMAGE_REFRESH_MS);

  window.setInterval(tickSunSequences, SEQUENCE_TICK_MS);
}

store.subscribe(() => {});
void boot();
