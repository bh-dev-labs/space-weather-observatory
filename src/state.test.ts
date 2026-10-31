/** Tests for the dataset clock. Run with `node --test src/state.test.ts`
 *  (no DOM is touched: `initialState` is never called here). */
import { test } from "node:test";
import assert from "node:assert/strict";
import { computeDatasetNow, datasetNow, datasetNowFor, wallClockDependentDiffer } from "./state.ts";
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
