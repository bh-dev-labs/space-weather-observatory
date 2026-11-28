/** General application settings: display time zone, local storage limits and
 *  reduced motion. The alert has its own dialog (alertBanner.ts), because its
 *  thresholds are a different kind of choice from how the app looks and stores.
 *
 *  As there, values are validated by the backend and a rejection is reported
 *  beside the form rather than silently coerced. */
import { button, el } from "./dom";
import { fmtInZone, supportedTimeZones, timeZoneChoices } from "./format";
import * as ipc from "./ipc";
import type { Settings } from "./types";

function systemTimeZone(): string | null {
  try {
    return new Intl.DateTimeFormat().resolvedOptions().timeZone || null;
  } catch {
    return null;
  }
}

export function openGeneralSettings(settings: Settings, onSaved: (s: Settings) => void): void {
  const dialog = el("dialog", { "aria-label": "Application settings" });
  const error = el("p", { class: "form-error", role: "alert" });

  const system = systemTimeZone();
  const zone = el("select", { id: "settings-time-zone" });
  for (const name of timeZoneChoices(settings.display_time_zone, supportedTimeZones(), system)) {
    const option = el("option", { value: name }, name === system ? `${name} (this computer)` : name);
    if (name === settings.display_time_zone) option.selected = true;
    zone.append(option);
  }
  // Shows what the chosen zone does to a time before it is saved.
  const preview = el("span", { class: "hint" });
  const updatePreview = () => {
    const now = new Date().toISOString();
    preview.textContent = zone.value === "UTC"
      ? "Times are shown in UTC only."
      : `Shown beside UTC, never instead of it. Now: ${fmtInZone(now, zone.value)}`;
  };
  zone.addEventListener("change", updatePreview);
  updatePreview();

  const num = (id: string, value: number, min: number, max: number) =>
    el("input", { type: "number", id, step: "1", min: String(min), max: String(max), value: String(value) });
  const cacheLimit = num("settings-cache-limit", settings.cache_limit_mb, 16, 10240);
  const retention = num("settings-retention", settings.snapshot_retention, 1, 10000);

  const reducedMotion = el("input", { type: "checkbox", id: "settings-reduced-motion" });
  reducedMotion.checked = settings.force_reduced_motion;

  const field = (labelText: string, control: HTMLElement, hint: string | HTMLElement) =>
    el("div", { class: "field" },
      el("label", { for: control.id }, labelText),
      control,
      typeof hint === "string" ? el("span", { class: "hint" }, hint) : hint);

  const body = el("div", { class: "dialog-body" },
    el("h2", {}, "Settings"),
    el("p", { class: "note" },
      "Stored in a settings file on this computer. Nothing here changes what is measured or how NOAA products are read."),
    field("Local time zone", zone, preview),
    field("Cache limit (MB)", cacheLimit,
      "Disk space for saved provider payloads, 16 to 10240. Oldest snapshots are removed first. Default 256."),
    field("Snapshots kept per product", retention,
      "How many retrieved copies of each product stay available for replay, 1 to 10000. Default 48."),
    field("Force reduced motion", reducedMotion,
      "Suppresses transitions even when the operating system does not ask for it. The system preference is always honoured."),
    error,
  );

  const close = () => { dialog.close(); dialog.remove(); };
  const actions = el("div", { class: "actions" });
  actions.append(
    button("Cancel", close, "ghost"),
    button("Save", async () => {
      error.textContent = "";
      // The backend stores these as whole numbers and owns the accepted
      // ranges; only a value it could not even parse is caught here, so the
      // message names the field instead of a deserialisation failure.
      const limit = Number(cacheLimit.value);
      const kept = Number(retention.value);
      if (cacheLimit.value.trim() === "" || !Number.isInteger(limit) || limit < 0) {
        error.textContent = "Cache limit must be a whole number of megabytes.";
        return;
      }
      if (retention.value.trim() === "" || !Number.isInteger(kept) || kept < 0) {
        error.textContent = "Snapshots kept must be a whole number.";
        return;
      }
      const next: Settings = {
        ...settings,
        display_time_zone: zone.value,
        cache_limit_mb: limit,
        snapshot_retention: kept,
        force_reduced_motion: reducedMotion.checked,
      };
      try {
        const saved = await ipc.saveSettings(next);
        close();
        onSaved(saved);
      } catch (e) {
        error.textContent = String(e);
      }
    }, "primary"),
  );

  // Escape closes a modal dialog without running close(); drop the element then too.
  dialog.addEventListener("close", () => dialog.remove(), { once: true });
  dialog.append(body, actions);
  document.body.append(dialog);
  dialog.showModal();
  zone.focus();
}
