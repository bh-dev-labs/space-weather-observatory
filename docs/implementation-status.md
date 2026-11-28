# Implementation status

Maintained so another session can resume. Dates are absolute (UTC).

## Decisions

| Date | Decision | Why |
|---|---|---|
| 2026-09-06 | Rust + Tauri v2.11 + TypeScript, no Go, no runtime Python | New repository; spec preference; single backend. |
| 2026-09-06 | Endpoints: `json/rtsw/rtsw_wind_1m.json`, `json/rtsw/rtsw_mag_1m.json`, `json/goes/primary/xrays-1-day.json`, `products/noaa-planetary-k-index-forecast.json`, `products/noaa-scales.json`, `products/alerts.json`, `json/ovation_aurora_latest.json`, `text/3-day-*.txt` | Resolved from product pages and inspected. The commonly cited `products/solar-wind/*-2-hour.json` paths return 404. |
| 2026-09-06 | Spacecraft is provenance data (`active` flag), never a product name | RTSW interleaves SOLAR1/ACE/IMAP; SWPC switches the active stream. |
| 2026-09-06 | Frozen demo dataset = real captured originals; alert demonstrations = separately labelled synthetic scenarios | Captured interval is quiet (max 381 km/s). Spec forbids inventing a storm; §13B permits clearly labelled demo values. |
| 2026-09-06 | Point-in-time bulletins (ALERT/SUMMARY) get status `issued`, never `active` | No validity window exists to be "in effect". |
| 2026-09-06 | Event-driven products' freshness judged by fetch time, not newest item | A quiet bulletin feed is not a stale feed. |
| 2026-09-06 | Staleness threshold = 10 cadences, floor 10 min | RTSW routinely lags 3–6 min; 5 min cried wolf. |
| 2026-09-06 | `datasetNow` from instantaneous series only, capped at assembly time | Kp interval starts (incl. a provider-stamped future interval) pushed "now" ahead of data. |
| 2026-09-06 | Hand-written canvas chart engine instead of a chart library | Direct control of gap-breaking, log exclusion, interval rendering, shared crosshair. |
| 2026-09-06 | Paired polar (azimuthal equidistant) aurora views, not a 3-D globe | Spec allows "paired polar views"; avoids a heavy graphics dependency; fallback text view included. |
| 2026-09-06 | Browser-preview shim (`src/devMock.ts`) serving frozen JSON | Screen capture and the Chrome extension were both unavailable to this session; needed for the 390 px / multi-resolution checks the spec asks for. Inert inside the desktop shell. |
| 2026-09-06 | Replay reconstructs "what was published at retrieval time" | That is what stored payloads contain; revised event times would need provider version history. |
| 2026-09-17 | Added Solar Cycle 25 progression (2 new products: observed monthly indices, predicted consensus panel) and a NOAA G/R/S scales panel in the side panel | Both were already fetched/parsed in part (scales) or entirely new (solar cycle) but never surfaced in the UI; closes a real gap between data collected and data taught. |
| 2026-09-17 | `observed_swpc_ssn` and `f10_7` in the solar-cycle observed product are `Option<f64>`, not raw `f64` | The `-1` sentinel is not confined to the `smoothed_*` fields as first assumed — confirmed against the captured fixture (negative in 2976/3332 and 3069/3332 rows) before shipping. |
| 2026-09-17 | Sun-image sequence playback fetches frames at explicit, evenly-spaced past instants and never autoplays | Consistent with the existing rule that imagery timestamps are always explicit; playback only starts on a user click, so it is never ambient motion reduced-motion settings would need to suppress. |
| 2026-09-17 | Fourth lesson ("G, R and S are three scales, not one storm score") added, using real frozen fixture values (S1 on 05 Sep, G1 forecast for 08 Sep) | Same fixture-driven, tested-against-data discipline as the first three lessons; no synthetic values introduced. |

## Completed

- Source contracts verified, captured, documented (`docs/sources.md`).
- `swo-core`: model, 7 parsers, time alignment, aggregation, flux classification, alert state machine (29 acceptance tests), interpretation rule layer, export — 123 unit tests + 5 perf tests.
- Backend: allow-listed fetcher with backoff/coalescing, SQLite store (idempotent, bounded, LKG-preserving), snapshot assembly with per-product degradation, 23 narrow commands, imagery (including sequence playback), demo, lessons — 66 tests.
- Frontend: full-height shell, alert banner + settings dialog + explanation, readings with gauge/sparkline, "What this means for you", 5-panel synchronized chart stack with keyboard navigation, side panel (detail / status / outlook / bulletins), timeline, footer, aurora paired polar view with coastlines, learn view with 4 lessons + 6 scenarios, sources view with cache controls — 10 Node tests.
- Live run on macOS verified: all 13 products fetched, stored, alert evaluated (monitoring).
- Docs: sources, alert, architecture, windows-build, privacy, licence proposal, README.
- CI: `ci.yml` (deterministic), `windows-release.yml` (unsigned x64 RC + SHA-256).

## Exact failures / open issues

- **Windows verification not performed.** No Windows machine was available; the workflow is configured but has not run. Every Windows-specific claim (install, WebView2 bootstrap, upgrade, uninstall) is untested.
- **Screen capture of the native window unavailable** in this session (macOS screen-recording permission and Chrome extension both absent). Native inspection was done via the app's own store/logs; visual inspection via headless-Chrome browser preview.
- PNG and vector SVG chart export are both implemented (`renderChartExportSvg` in `src/chart.ts`, regenerated from the series data rather than the canvas bitmap).
- Window bounds save/restore is wired; multi-monitor native verification remains open.
- Local display time zone is shown in the detail panel; the main timeline remains explicitly UTC.
- Sun-image sequence play/pause is implemented (`get_sun_image_sequence`, `src/sources.ts`); verified via unit tests and a live provider fetch (SQLite cache), **not** via a GUI interaction pass — the Chrome extension was unavailable this session too.
- Saved-snapshot replay picker is implemented; native interaction verification remains open.
- `three_day_geomag_forecast` is parsed and shown in status but not rendered as its own panel.
- Uninstall-time data purge option not offered by the installer (manual path documented).

## Review continuation — 2026-09-06

Fixed chart ResizeObserver cleanup, constant-decade log domains, pause/range control updates,
visible application errors, forced reduced-motion handling, replay alert source/clock and
atomic memory updates, stale live imagery leaking into replay, polling cache enforcement,
and older responses replacing newer in-memory payloads. Added a saved-snapshot picker that
selects the newest retained payload per product at or before the chosen retrieval time.
CI now runs frontend tests on Node 24; Windows artifacts use the workspace target directory.

Validation: 225 Rust tests, 12 frontend tests, production frontend build and strict Clippy pass.
The browser automation connector reports no available browser; updated UI interactions have
not been visually verified in this continuation. See release-readiness.md for packaging results.

## Next actions (in order)

1. Run Windows CI (`scripts/build-windows.ps1` via `.github/workflows/windows-release.yml`) and the clean-machine checklist in `docs/windows-build.md`.
2. Verify native replay, exports, focus order, multi-monitor window restoration, and the new sun-image sequence playback controls — all via a real GUI pass (browser automation was unavailable in every session so far).
3. Extend configurable local time display to the timeline.

## Maintenance pass — 2026-10-23

Toolchain and dependencies moved to current versions: Rust 2024 edition with a 1.90 floor
(Tauri 2.12 requires it; `swo-mcp` no longer needs its own floor), Tauri 2.12 / plugins,
reqwest 0.13.5, tokio 1.54, rmcp 3.7, sha2 0.11, base64 0.23, dirs 7; TypeScript 7.0,
Vite 8.3, Tauri JS 2.12. `cargo audit` is clean of vulnerabilities (rustls, quinn-proto,
rustls-webpki, webpki-root-certs advisories resolved); remaining warnings are unmaintained
GTK/zbus crates pulled in only by Tauri on Linux. `npm audit` reports zero findings.

Security audit (no high or medium findings) and performance audit were run; everything they
raised was implemented: parser bounds checks in `ovation.rs` and `bulletins.rs`, redirect
and HTTPS policy plus response-size caps in `providers.rs`, bounded `step_minutes` and
digit-only Helioviewer ids in `imagery.rs`, settings range validation, a scoped
`opener:allow-open-url` capability, SHA-pinned GitHub Actions with `permissions: contents:
read`, a `cargo audit` CI job, a release profile (`lto = "fat"`, `strip`), demo fixtures
and source maps kept out of the desktop bundle, a cached assembled dashboard, cheaper SQLite
limit enforcement, and render coalescing in the chart stack. A GitHub Pages workflow now
publishes the browser preview on push to `main` (enable Pages → "GitHub Actions" once).
Two Claude Code subagents live in `.claude/agents/`: `critic` (adversarial read-only review)
and `tester` (writes and runs tests only).

## Review pass — 2026-11-28

Dependencies refreshed (rusqlite 0.43, rmcp 3.12, Tauri 2.12.7, Vite 8.4; Tauri 2.13 is held
back until `tauri-plugin-dialog` resolves with it on Linux). All 13 SWPC endpoints and both
Helioviewer sources were re-verified live (`docs/sources.md`). A whole-codebase review
followed; what it raised and what was done:

- **Freshness means "last seen", not "first seen".** Cache schema 2 adds
  `snapshots.last_seen_at` (migrated in place). A feed that keeps answering with unchanged
  bytes stays fresh, and a provider that returns to an earlier payload is reported as
  currently saying it. `swo-mcp` reads schema 1 and 2 and measures ages the same way.
- **Refresh failures are recorded.** A transport error, a non-2xx status, or a 2xx body the
  product's own parser rejects sets the product to `error` with a dated message, backs off,
  and never replaces last-known-good.
- **Bulletins.** Watches expire at the end of their last forecast day; "supersedes prior
  watches" spans every `WATA*` level; `CANCEL WATCH`, `CONTINUED ALERT` and related
  headings are recognised.
- **Assembly.** Every polled product has a status row (13, was 11). Kp taken from the
  fallback product carries that product's provenance and key
  (`noaa-swpc:planetary_k_index:kp_estimated`). Two GOES satellites in one band are joined
  into one series. Present-tense statements are made only from current data.
- **Store and commands.** An unreadable stored timestamp is an error rather than "now";
  replay refuses a selection it cannot load in full; export applies each bound it reports.
- **UI.** General settings dialog (time zone, cache limit, retention, reduced motion),
  local-time labels on the timeline, a geomagnetic-forecast panel (Ap and activity
  probabilities are now parsed), sun imagery refreshed every 10 minutes while live, aurora
  and status ages measured against the right clock.
- **Hardening and cleanup.** The Ollama client follows no redirects and bypasses proxies
  for a loopback endpoint; the unused Tauri asset protocol is off; RTSW "active" is read
  from the newest row; out-of-range aurora values are rejected; alert history is capped at
  200 episodes; dead code removed; `THIRD-PARTY.md` regenerated; `region_label` (never
  read) removed from settings.

Validation: 304 Rust tests (156 core + 5 perf, 38 swo-mcp, 105 desktop), 37 frontend tests,
strict Clippy, `cargo fmt --check`, type check and production build pass. The new dialog and
panels were checked in a headless-Chrome render of the browser preview (page and side-panel
content), not by interacting with the native window.

Not done: the solar-cycle `ssn` and predicted fields still have no `-1` sentinel handling,
because that needs `Option<f64>` in a serialized shape three consumers read, and no captured
payload contains a negative value there. The alert evaluator still does not compare source
identity across a spacecraft change; `docs/solar-wind-alert.md` now says so.
