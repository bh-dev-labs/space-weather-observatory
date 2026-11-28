/** Tests for resolving the Kp series key. Run with `node --test src/types.test.ts`. */
import { test } from "node:test";
import assert from "node:assert/strict";
import { kpSeriesKey, resolveSeriesKey, SERIES } from "./types.ts";

test("Kp resolves to whichever of the two products supplies the series", () => {
  assert.equal(kpSeriesKey({ [SERIES.kp]: 1 }), SERIES.kp);
  assert.equal(kpSeriesKey({ [SERIES.kpFallback]: 1 }), SERIES.kpFallback);
  // Both present: the forecast product wins.
  assert.equal(kpSeriesKey({ [SERIES.kp]: 1, [SERIES.kpFallback]: 1 }), SERIES.kp);
  // Neither: the primary key, which then simply misses.
  assert.equal(kpSeriesKey({}), SERIES.kp);
});

test("a focus on either Kp key follows the series that is present; other keys pass through", () => {
  const fallbackOnly = { [SERIES.kpFallback]: 1, [SERIES.speed]: 1 };
  assert.equal(resolveSeriesKey(fallbackOnly, SERIES.kp), SERIES.kpFallback);
  assert.equal(resolveSeriesKey(fallbackOnly, SERIES.kpFallback), SERIES.kpFallback);
  assert.equal(resolveSeriesKey({ [SERIES.kp]: 1 }, SERIES.kpFallback), SERIES.kp);
  assert.equal(resolveSeriesKey(fallbackOnly, SERIES.speed), SERIES.speed);
  assert.equal(resolveSeriesKey(fallbackOnly, "unknown:key"), "unknown:key");
});
