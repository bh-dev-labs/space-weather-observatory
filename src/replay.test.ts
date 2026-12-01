import { test } from "node:test";
import assert from "node:assert/strict";
import { replayIndex, replayTimeLabel } from "./replay.ts";

test("replay uses the latest available product snapshot without borrowing future data", () => {
  const row = (id: number, product: string, hour: number) => ({ id, product, retrieved_at: `2026-09-06T${String(hour).padStart(2, "0")}:00:00Z` });
  const snapshots = [row(4, "wind", 12), row(1, "wind", 10), row(2, "mag", 10), row(3, "wind", 11), row(5, "aurora", 13)];
  const { snapshotsAt } = replayIndex(snapshots);
  assert.deepEqual(snapshotsAt("2026-09-06T11:30:00Z").sort(), [2, 3]);
  assert.deepEqual(snapshotsAt("2026-09-06T09:00:00Z"), []);
});

test("replay preserves nanosecond order and breaks exact ties by snapshot ID", () => {
  const second = "2026-09-06T12:00:00";
  const times = ["Z", ".001Z", ".001000001Z"].map((suffix) => second + suffix);
  const row = (id: number, i: number) => ({ id, product: "wind", retrieved_at: times[i]! });
  const index = replayIndex([row(9, 0), row(3, 2), row(7, 1), row(4, 1)]);
  assert.equal(replayTimeLabel(times[2]!), "2026-09-06 12:00:00.001000001 UTC");
  assert.deepEqual(index.times, [...times].reverse());
  assert.deepEqual(times.map(index.snapshotsAt), [[9], [7], [3]]);
});

test("an older selection includes a faster product beyond its 500 newest snapshots", () => {
  const wind = Array.from({ length: 601 }, (_, i) => ({
    id: i + 1, product: "wind", retrieved_at: new Date(i * 1000).toISOString(),
  }));
  const cutoff = wind[10]!.retrieved_at;
  const index = replayIndex([...wind, { id: 602, product: "mag", retrieved_at: cutoff }]);
  assert.deepEqual(index.snapshotsAt(cutoff), [11, 602]);
});
