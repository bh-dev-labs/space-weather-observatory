/** Tests for the dataset clock. Run with `node --test src/state.test.ts`
 *  (no DOM is touched: `initialState` is never called here). */
import { test } from "node:test";
import assert from "node:assert/strict";
import {
  computeDatasetNow, datasetNow, datasetNowFor, effectiveReducedMotion, shouldRefreshSunImages, statusAgeBasis,
  wallClockDependentDiffer,
} from "./state.ts";
import type { ForecastRecord, KpInterval, ProductStatus } from "./types.ts";
import type { Dashboard, Observation, Series } from "./types.ts";

const t0 = Date.UTC(2026, 8, 6, 0, 0, 0);
const obs = (min: number, value: number | null, precision: Observation["time_precision"] = "instant"): Observation => ({
  time: new Date(t0 + min * 60_000).toISOString(),
  time_precision: precision,
  value,
  quality: value === null ? "missing" : "good",
});
function series(samples: Observation[]): Series {
  return {
    id: { provider: "p", product: "x", measurement: "m" },
    label: "m", unit: "u", nominal_cadence_seconds: 60,
    aggregation: { kind: "raw" },
    provenance: { source_url: "https://example.invalid", retrieved_at: "2026-09-06T00:00:00Z" },
    samples,
  };
}
function dashboard(assembledMin: number, s: Record<string, Series>): Dashboard {
  return {
    mode: "live", assembled_at: new Date(t0 + assembledMin * 60_000).toISOString(), snapshot_id: "snap",
    app_version: "0", schema_version: 1, series: s, statuses: [], wind_spacecraft: null, mag_spacecraft: null,
    xray_satellite: null, kp: [], scales: [], bulletins: [], three_day: null, three_day_geomag: null, aurora: null,
    statements: [], solar_cycle_observed: [], solar_cycle_predicted: [],
  };
}

test("the dataset clock is the newest accepted instantaneous sample, capped at assembly", () => {
  const d = dashboard(100, {
    speed: series([obs(0, 1), obs(10, 2), obs(12, null)]),
    kp: series([obs(0, 3, "interval"), obs(180, 4, "interval")]), // a future forecast interval is ignored
  });
  assert.equal(computeDatasetNow(d), t0 + 10 * 60_000);
  // Assembly earlier than the data caps the clock.
  assert.equal(computeDatasetNow(dashboard(5, { speed: series([obs(10, 2)]) })), t0 + 5 * 60_000);
  // No instantaneous data at all: the assembly time stands in.
  assert.equal(computeDatasetNow(dashboard(7, {})), t0 + 7 * 60_000);
});

test("datasetNow is memoised per dashboard object", () => {
  const d = dashboard(100, { speed: series([obs(0, 1), obs(10, 2)]) });
  const first = datasetNowFor(d);
  assert.equal(first, t0 + 10 * 60_000);
  // Mutating the samples behind the cache does not change the answer: the
  // same object is served from memory. A new object is recomputed.
  d.series["speed"]!.samples.push(obs(50, 3));
  assert.equal(datasetNowFor(d), first);
  assert.equal(datasetNowFor({ ...d }), t0 + 50 * 60_000);
  assert.equal(datasetNow({ dashboard: d }), first);
});

test("without a dashboard the wall clock is used", () => {
  const before = Date.now();
  const v = datasetNow({ dashboard: null });
  assert.ok(v >= before && v <= Date.now());
});

test("a poll with unchanged payloads still re-renders when wall-clock judgements move", () => {
  const status = (state: ProductStatus["state"]): ProductStatus => ({ product: "alerts", state });
  const bulletin = (status: ForecastRecord["status"], validTo?: string): ForecastRecord => ({
    provider: "noaa-swpc", product_id: "alerts", serial: "1", issued_at: "2026-09-06T00:00:00Z",
    text: "", headline: "", status, source_url: "https://example.invalid",
    ...(validTo ? { valid_to: validTo } : {}),
  });
  const kpCell = (): KpInterval => ({ observation: obs(0, 3, "interval"), kind: "estimated" } as KpInterval);
  const base = dashboard(0, {});
  const same = { ...base, statuses: [status("ok")], bulletins: [bulletin("active", "2026-09-06T06:00:00Z")], kp: [kpCell()] };
  const twin = { ...same, statuses: [status("ok")], bulletins: [bulletin("active", "2026-09-06T06:00:00Z")], kp: [kpCell()] };
  assert.equal(wallClockDependentDiffer(same, twin), false, "identical judgements need no re-render");
  assert.equal(wallClockDependentDiffer(same, { ...twin, statuses: [status("stale")] }), true, "a freshness flip re-renders");
  assert.equal(wallClockDependentDiffer(same, { ...twin, bulletins: [bulletin("expired", "2026-09-06T06:00:00Z")] }), true, "an expiring warning re-renders");
  assert.equal(wallClockDependentDiffer(same, { ...twin, kp: [kpCell(), kpCell()] }), true, "a Kp interval that has just started re-renders");
});

test("sample-timed products age their newest sample against the dataset clock", () => {
  const s: ProductStatus = {
    product: "rtsw_wind_1m", state: "ok",
    last_success: "2026-09-06T18:04:33Z", last_sample_time: "2026-09-06T17:59:00Z",
  };
  const basis = statusAgeBasis(s, Date.parse("2026-09-06T18:01:00Z"), "2026-09-06T18:04:33Z");
  assert.equal(basis.time, "2026-09-06T17:59:00Z");
  assert.equal(basis.now.toISOString(), "2026-09-06T18:01:00.000Z");
});

test("fetch-timed products age the last fetch against the assembly time", () => {
  // The prediction's newest item is years ahead; the feed is still healthy.
  const s: ProductStatus = {
    product: "solar_cycle_predicted", state: "ok",
    last_success: "2026-09-06T18:00:00Z", last_sample_time: "2030-12-01T00:00:00Z",
  };
  const basis = statusAgeBasis(s, Date.parse("2026-09-06T17:55:00Z"), "2026-09-06T18:04:00Z");
  assert.equal(basis.time, "2026-09-06T18:00:00Z");
  // Not the dataset clock, which sits behind the fetch and would read "in the future".
  assert.equal(basis.now.toISOString(), "2026-09-06T18:04:00.000Z");

  // A fetch stamped after assembly is "just now", never a future event.
  const late = statusAgeBasis({ ...s, last_success: "2026-09-06T18:05:00Z" }, 0, "2026-09-06T18:04:00Z");
  assert.equal(late.now.toISOString(), "2026-09-06T18:05:00.000Z");

  // Never fetched successfully: fall back to the item time rather than nothing.
  const never = statusAgeBasis({ product: "alerts", state: "error", last_sample_time: "2026-09-06T12:00:00Z" },
    0, "2026-09-06T18:04:00Z");
  assert.equal(never.time, "2026-09-06T12:00:00Z");
});

test("reduced motion is the OS preference or the forced setting", () => {
  assert.equal(effectiveReducedMotion(false, null), false);
  assert.equal(effectiveReducedMotion(false, { force_reduced_motion: false }), false);
  assert.equal(effectiveReducedMotion(false, { force_reduced_motion: true }), true);
  assert.equal(effectiveReducedMotion(true, { force_reduced_motion: false }), true);
  assert.equal(effectiveReducedMotion(true, null), true);
});

test("sun imagery refreshes only in live mode with no sequence playing", () => {
  const live = dashboard(0, {});
  const seq = { frames: [], index: 0, playing: false, loading: false, error: null };
  assert.equal(shouldRefreshSunImages({ dashboard: live, sunSequences: {} }), true);
  assert.equal(shouldRefreshSunImages({ dashboard: live, sunSequences: { aia193: seq } }), true);
  assert.equal(shouldRefreshSunImages({ dashboard: live, sunSequences: { aia193: seq, aia304: { ...seq, playing: true } } }), false);
  assert.equal(shouldRefreshSunImages({ dashboard: { ...live, mode: "demo" }, sunSequences: {} }), false);
  assert.equal(shouldRefreshSunImages({ dashboard: { ...live, mode: "replay" }, sunSequences: {} }), false);
  assert.equal(shouldRefreshSunImages({ dashboard: null, sunSequences: {} }), false);
});
