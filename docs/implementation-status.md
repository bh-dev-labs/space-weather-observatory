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
