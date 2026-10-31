/** Pure-function tests for the chart engine, plus a seven-day timing run.
 *  Run with `npm test` (Node's built-in runner, no browser). */
import { test } from "node:test";
import assert from "node:assert/strict";
import { ChartStack, seriesTimes } from "./chart.ts";
import type { Observation, Series } from "./types.ts";

function series(samples: Observation[], cadence = 60): Series {
  return {
    id: { provider: "p", product: "x", measurement: "m" },
    label: "m", unit: "u", nominal_cadence_seconds: cadence,
    aggregation: { kind: "raw" },
    provenance: { source_url: "https://example.invalid", retrieved_at: "2026-09-06T00:00:00Z" },
    samples,
  };
}

const t0 = Date.UTC(2026, 8, 6, 0, 0, 0);
const obs = (min: number, value: number | null): Observation => ({
  time: new Date(t0 + min * 60_000).toISOString(),
  time_precision: "instant",
  value,
  quality: value === null ? "missing" : "good",
});

test("segments break across gaps and missing samples, matching the backend rule", () => {
  const s = series([obs(0, 1), obs(1, 2), obs(11, 3), obs(12, null), obs(13, 4)]);
  const segs = ChartStack.segments(s);
  assert.equal(segs.length, 3);
  assert.deepEqual(segs.map((g) => g.length), [2, 1, 1]);
});

test("nearest never interpolates and never exceeds the tolerance", () => {
  const s = series([obs(0, 10), obs(5, 20)]);
  assert.equal(ChartStack.nearest(s, t0 + 4 * 60_000, 120_000)?.value, 20);
  assert.equal(ChartStack.nearest(s, t0 + 60 * 60_000, 120_000), null);
});

test("nearest skips missing samples rather than returning null values", () => {
  const s = series([obs(0, 10), obs(1, null)]);
  assert.equal(ChartStack.nearest(s, t0 + 60_000, 120_000)?.value, 10);
});

test("seven-day minute-cadence series: selection lookup p95 under 100 ms", () => {
  const samples: Observation[] = [];
  for (let m = 0; m < 7 * 24 * 60; m++) samples.push(obs(m, m % 97 === 0 ? null : 380 + (m % 23)));
  const s = series(samples);
  const times: number[] = [];
  for (let i = 0; i < 300; i++) {
    const at = t0 + ((i * 20) % samples.length) * 60_000 + 17_000;
    const start = performance.now();
    ChartStack.nearest(s, at, 60_000);
    times.push(performance.now() - start);
  }
  times.sort((a, b) => a - b);
  const p95 = times[Math.floor(times.length * 0.95)]!;
  console.log(`TS nearest over ${samples.length} samples: p95 ${p95.toFixed(3)} ms`);
  assert.ok(p95 < 100, `p95 ${p95} ms`);

  const segStart = performance.now();
  const segs = ChartStack.segments(s);
  const segMs = performance.now() - segStart;
  console.log(`TS segments: ${segs.length} segments in ${segMs.toFixed(3)} ms`);
  assert.ok(segMs < 100);
});

test("an interval bar longer than the visible range is clipped to the plot area", async () => {
  const { clipBar } = await import("./chart.ts");
  // A 3-hour Kp bar seen while zoomed to one hour: it spans the whole plot and no further.
  const bar = clipBar(-2000, 9000, 1000);
  assert.ok(bar);
  assert.equal(bar.x, 76);
  assert.equal(bar.x + bar.w, 1000 - 18);
  // A bar that is wholly outside the plot draws nothing.
  assert.equal(clipBar(-500, 20, 1000), null);
  assert.equal(clipBar(990, 1100, 1000), null);
  // An ordinary bar keeps its one-pixel gaps.
  assert.deepEqual(clipBar(200, 300, 1000), { x: 201, w: 98 });
});

test("X-ray axis ticks are labelled with the flare class they mark", async () => {
  const { xrayTickLabel } = await import("./chart.ts");
  assert.equal(xrayTickLabel(1e-8), "A  1e-8");
  assert.equal(xrayTickLabel(1e-6), "C  1e-6");
  assert.equal(xrayTickLabel(1e-4), "X  1e-4");
  assert.equal(xrayTickLabel(1e-9), "1e-9", "below class A there is no letter");
});

test("seriesTimes parses every sample once and is cached per Series object", () => {
  const s = series([obs(0, 1), obs(1, 2), obs(2, null)]);
  const times = seriesTimes(s);
  assert.ok(times instanceof Float64Array);
  assert.deepEqual(Array.from(times), [t0, t0 + 60_000, t0 + 120_000]);
  // Same object back: the parse is not repeated on the next draw.
  assert.equal(seriesTimes(s), times);
  assert.equal(ChartStack.segments(s), ChartStack.segments(s));
  // A different Series object (a new snapshot) gets its own index.
  assert.notEqual(seriesTimes(series([obs(0, 1)])), times);
});

test("domainFor only considers samples inside the range, using pre-parsed times", () => {
  const s = series([obs(0, 100), obs(10, 200), obs(20, 900)]);
  const panel = { id: "p", title: "p", unit: "u", scale: "linear" as const, series: [{ series: s, colour: "#fff" }] };
  // The 900 at minute 20 is outside the range and must not stretch the axis.
  const d = ChartStack.domainFor(panel, { start: t0, end: t0 + 15 * 60_000 });
  assert.equal(d.min, 100 - 10);
  assert.equal(d.max, 200 + 10);
  // Nothing in range: the documented fallback domain.
  assert.deepEqual(ChartStack.domainFor(panel, { start: t0 + 3600_000, end: t0 + 7200_000 }), { min: 0, max: 1 });
  // Log scales drop non-positive values rather than failing.
  const logPanel = { ...panel, scale: "log" as const, series: [{ series: series([obs(0, 0), obs(1, 2e-6)]), colour: "#fff" }] };
  assert.deepEqual(ChartStack.domainFor(logPanel, { start: t0, end: t0 + 3600_000 }), { min: 1e-6, max: 1e-5 });
});

test("scheduleRender draws immediately where there is no frame scheduler", () => {
  (globalThis as any).ResizeObserver ??= class { observe() {} disconnect() {} };
  (globalThis as any).window ??= { devicePixelRatio: 1 };
  (globalThis as any).getComputedStyle ??= () => ({ getPropertyValue: () => "" });
  const noop = () => {};
  let draws = 0;
  // render() resets the transform exactly once per draw.
  const base = { measureText: () => ({ width: 40 }), setTransform: () => { draws++; } };
  const ctx2d = new Proxy(base, { get: (t, k) => (k in t ? (t as any)[k] : noop) });
  const canvas: any = {
    getContext: () => ctx2d,
    getBoundingClientRect: () => ({ width: 900, height: 420, top: 0, left: 0 }),
    addEventListener() {},
    style: {},
    width: 900,
    height: 420,
  };
  const chart = new ChartStack(canvas);
  const before = draws;
  assert.equal(typeof (globalThis as any).requestAnimationFrame, "undefined");
  chart.setPanels([{ id: "s", title: "s", unit: "u", scale: "linear", series: [{ series: series([obs(0, 1), obs(1, 2)]), colour: "#fff" }] }]);
  chart.setRange({ start: t0, end: t0 + 60_000 });
  // Each setter rendered synchronously.
  assert.equal(draws - before, 2);
  chart.destroy();
  chart.scheduleRender();
  assert.equal(draws - before, 2, "a destroyed chart never draws again");
});
