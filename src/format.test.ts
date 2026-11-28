import { test } from "node:test";
import assert from "node:assert/strict";
import {
  bzOrientation, csvSafe, fluxClass, fmtAge, fmtFlux, fmtUtc, fmtWithUnit, localLabel, NO_VALUE,
  supportedTimeZones, timeZoneChoices,
} from "./format.ts";

test("flux class mirrors the Rust classification on the long band", () => {
  assert.equal(fluxClass(5.2e-6), "C5.2");
  assert.equal(fluxClass(1e-4), "X1.0");
  assert.equal(fluxClass(9.99e-7), "B10.0");
  assert.equal(fluxClass(0), null);
  assert.equal(fluxClass(-1), null);
  assert.equal(fluxClass(null), null);
});

test("missing values never print as zero or as quiet", () => {
  assert.equal(fmtWithUnit(null, "km/s"), NO_VALUE);
  assert.equal(fmtFlux(0), NO_VALUE);
  assert.equal(bzOrientation(undefined), NO_VALUE);
  assert.equal(fmtAge(null), "no data");
});

test("Bz sign carries meaning", () => {
  assert.equal(bzOrientation(-4.2), "southward");
  assert.equal(bzOrientation(3), "northward");
});

test("UTC display is explicit about the zone", () => {
  assert.equal(fmtUtc("2026-09-06T17:59:00Z"), "2026-09-06 17:59 UTC");
});

test("ages are measured against the supplied clock, not the wall clock", () => {
  const now = new Date("2026-09-06T18:04:33Z");
  assert.equal(fmtAge("2026-09-06T17:59:00Z", now), "6 min ago");
});

test("csv text guard exists for the frontend too", () => {
  assert.equal(csvSafe("=1+1"), "'=1+1");
  assert.equal(csvSafe("plain"), "plain");
});

test("a local label appears only for a configured zone other than UTC", () => {
  const iso = "2026-09-06T17:59:00Z";
  assert.equal(localLabel(iso, "UTC"), null);
  assert.equal(localLabel(iso, undefined), null);
  assert.equal(localLabel(null, "Europe/Berlin"), null);
  assert.equal(localLabel("not a time", "Europe/Berlin"), null);
  const label = localLabel(iso, "Europe/Berlin");
  assert.ok(label && label.startsWith("2026-09-06 19:59"), String(label));
});

test("time-zone choices put UTC first and never drop the current setting", () => {
  assert.deepEqual(timeZoneChoices("UTC", ["Europe/Berlin", "UTC", "America/Denver"]),
    ["UTC", "America/Denver", "Europe/Berlin"]);
  // A zone the runtime does not list (hand-edited settings) stays selectable.
  assert.deepEqual(timeZoneChoices("Etc/GMT+5", ["Europe/Berlin"]), ["UTC", "Etc/GMT+5", "Europe/Berlin"]);
  // Runtime cannot enumerate zones: UTC, the system zone and the current one remain.
  assert.deepEqual(timeZoneChoices("Asia/Tokyo", null, "Europe/Berlin"), ["UTC", "Asia/Tokyo", "Europe/Berlin"]);
  assert.deepEqual(timeZoneChoices("UTC", null, null), ["UTC"]);
});

test("every zone the runtime offers passes the backend's zone-name pattern", () => {
  const zones = supportedTimeZones();
  if (!zones) return; // runtime cannot enumerate; nothing to check
  const accepted = /^[A-Za-z0-9_+\-/]{1,64}$/;
  assert.deepEqual(zones.filter((z) => !accepted.test(z)), []);
});
