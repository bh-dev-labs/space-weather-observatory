/** Pure shaping for the geomagnetic forecast panel: what each line and table
 *  cell says, kept apart from the DOM so it can be tested directly. */
import type { ActivityProbabilities, ApForecast, KpForecastCell } from "./types";

/** Highest forecast Kp per UTC day, in the order the days first appear. */
export function dailyMaxKp(cells: readonly KpForecastCell[]): { day: string; max: number; scale: string | null }[] {
  const days = new Map<string, { max: number; scale: string | null }>();
  for (const cell of cells) {
    const day = cell.interval_start.slice(0, 10);
    const prev = days.get(day);
    if (!prev || cell.kp > prev.max) days.set(day, { max: cell.kp, scale: cell.noaa_scale });
  }
  return [...days].map(([day, v]) => ({ day, ...v }));
}

/** The Ap line as labelled parts, each value beside the day it belongs to.
 *  The provider's own three kinds stay distinct: an estimate is never shown
 *  as an observation, nor a prediction as either. Empty when nothing was
 *  published. */
export function apParts(ap: ApForecast | null | undefined): { kind: "Observed" | "Estimated" | "Predicted"; text: string }[] {
  if (!ap) return [];
  const parts: { kind: "Observed" | "Estimated" | "Predicted"; text: string }[] = [];
  if (ap.observed) parts.push({ kind: "Observed", text: `${ap.observed.date}: ${ap.observed.ap}` });
  if (ap.estimated) parts.push({ kind: "Estimated", text: `${ap.estimated.date}: ${ap.estimated.ap}` });
  if (ap.predicted.length) {
    parts.push({ kind: "Predicted", text: ap.predicted.map((p) => `${p.date}: ${p.ap}`).join(", ") });
  }
  return parts;
}

/** The activity-probability table as text cells: one row per provider level,
 *  one column per day. A row shorter than the day list leaves its missing
 *  cells as "—" rather than shifting values under the wrong day or printing
 *  0%. Null when there is nothing to tabulate. */
export function probabilityTable(
  p: ActivityProbabilities | null | undefined,
): { days: string[]; rows: { level: string; cells: string[] }[] } | null {
  if (!p || !p.days.length || !p.rows.length) return null;
  return {
    days: p.days,
    rows: p.rows.map((row) => ({
      level: row.level,
      cells: p.days.map((_, i) => {
        const v = row.percent[i];
        return typeof v === "number" && Number.isFinite(v) ? `${v}%` : "—";
      }),
    })),
  };
}
