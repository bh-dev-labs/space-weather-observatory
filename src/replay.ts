import type { SnapshotRef } from "./types";

/** Chrono serializes UTC retrieval times with a Z suffix and up to nine
 * fractional digits. Removing the suffix orders both whole seconds and
 * their fractions correctly, without rounding through JavaScript Date. */
function retrievalKey(time: string): string {
  return time.slice(0, -1);
}

/** Keep the full retrieval precision visible when two choices share a second. */
export function replayTimeLabel(time: string): string {
  return retrievalKey(time).replace("T", " ") + " UTC";
}

export function replayIndex(snapshots: SnapshotRef[]) {
  const byProduct = new Map<string, { time: string; id: number }[]>();
  const times = new Set<string>();
  for (const snapshot of snapshots) {
    const time = snapshot.retrieved_at;
    times.add(time);
    const rows = byProduct.get(snapshot.product) ?? [];
    rows.push({ time: retrievalKey(time), id: snapshot.id });
    byProduct.set(snapshot.product, rows);
  }
  for (const rows of byProduct.values()) {
    rows.sort((a, b) => a.time < b.time ? -1 : a.time > b.time ? 1 : a.id - b.id);
  }
  return {
    times: [...times].sort((a, b) => {
      const x = retrievalKey(a);
      const y = retrievalKey(b);
      return x > y ? -1 : x < y ? 1 : 0;
    }),
    snapshotsAt(at: string): number[] {
      const cutoff = retrievalKey(at);
      const ids: number[] = [];
      for (const rows of byProduct.values()) {
        let lo = 0;
        let hi = rows.length;
        while (lo < hi) {
          const mid = Math.floor((lo + hi) / 2);
          if (rows[mid]!.time <= cutoff) lo = mid + 1;
          else hi = mid;
        }
        if (lo > 0) ids.push(rows[lo - 1]!.id);
      }
      return ids;
    },
  };
}
