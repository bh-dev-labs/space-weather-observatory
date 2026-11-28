/** Tests for the geomagnetic forecast panel's text shaping. Run with
 *  `node --test src/geomag.test.ts`. */
import { test } from "node:test";
import assert from "node:assert/strict";
import { apParts, dailyMaxKp, probabilityTable } from "./geomag.ts";

const cell = (start: string, kp: number, scale: string | null = null) =>
  ({ interval_start: start, interval_seconds: 10800, kp, noaa_scale: scale });

test("daily maximum Kp keeps the day order and the label of the highest interval", () => {
  assert.deepEqual(dailyMaxKp([
    cell("2026-09-06T00:00:00Z", 1.67),
    cell("2026-09-06T03:00:00Z", 5, "G1"),
    cell("2026-09-06T06:00:00Z", 4.33),
    cell("2026-09-07T00:00:00Z", 3.33),
  ]), [
    { day: "2026-09-06", max: 5, scale: "G1" },
    { day: "2026-09-07", max: 3.33, scale: null },
  ]);
  assert.deepEqual(dailyMaxKp([]), []);
});

test("the Ap line keeps observed, estimated and predicted apart, each with its date", () => {
  assert.deepEqual(apParts({
    observed: { date: "2026-09-04", ap: 8 },
    estimated: { date: "2026-09-05", ap: 12 },
    predicted: [{ date: "2026-09-06", ap: 15 }, { date: "2026-09-07", ap: 10 }],
  }), [
    { kind: "Observed", text: "2026-09-04: 8" },
    { kind: "Estimated", text: "2026-09-05: 12" },
    { kind: "Predicted", text: "2026-09-06: 15, 2026-09-07: 10" },
  ]);
  // Sections the issue did not publish are left out, not shown as zero.
  assert.deepEqual(apParts({ observed: null, estimated: { date: "2026-09-05", ap: 0 }, predicted: [] }),
    [{ kind: "Estimated", text: "2026-09-05: 0" }]);
  assert.deepEqual(apParts(null), []);
  assert.deepEqual(apParts(undefined), []);
});

test("probability cells stay under their own day and a missing value is not 0%", () => {
  assert.deepEqual(probabilityTable({
    days: ["2026-09-06", "2026-09-07", "2026-09-08"],
    rows: [
      { level: "Active", percent: [35, 20, 0] },
      { level: "Minor storm", percent: [15, 5] },
    ],
  }), {
    days: ["2026-09-06", "2026-09-07", "2026-09-08"],
    rows: [
      { level: "Active", cells: ["35%", "20%", "0%"] },
      { level: "Minor storm", cells: ["15%", "5%", "—"] },
    ],
  });
  assert.equal(probabilityTable(null), null);
  assert.equal(probabilityTable(undefined), null);
  assert.equal(probabilityTable({ days: [], rows: [] }), null);
});
