# Configuration

[README](../../README.md) → [Getting started](getting-started.md) → **Configuration** → [Live input](live-input.md) · [Development](development.md) · [All documentation](../README.md) · [Español](configuration.es.md)

<a id="build-features-all-off-by-default"></a>

## Build features

All off by default.

| Feature | Adds | Platform |
|---|---|---|
| `screen` | `--source screen`: the primary monitor through `xcap` (interim) | Windows, macOS, Linux |
| `native-input` | `--input native`: `enigo` input (interim; implies `screen`; never acts live, see below) | Windows, macOS, Linux |
| `dxgi` | `--source dxgi`: DXGI Desktop Duplication of one output | Windows |
| `sendinput` | `--input sendinput`: Win32 `SendInput` (implies `dxgi`) | Windows |
| `onnx` | the ONNX detector of `[models]`; ONNX Runtime is loaded at run time from the library the operator pins, nothing is downloaded at build time | any |
| `directml` | `[models] detector_execution_provider = "directml"`: the detector on DirectML (implies `onnx`); needs an ONNX Runtime build with DirectML and a pinned `DirectML.dll` | Windows |
| `winrt-ocr` | `[models] ocr = "winrt"`: the OCR built into Windows | Windows |
| `uia` | `[models] accessibility = "uia"`: the foreground window's UI Automation tree as evidence fused with the visual path ([ADR-0017](../adr/0017-ui-automation-evidence-fused-with-vision.md)); needs `--source dxgi` or `screen` | Windows |

`serve` and `demo` take the same options:

| Option | Values | Default |
|---|---|---|
| `--config PATH` | a configuration file (below) | the dossier template's values |
| `--source` | `sim` (simulated desktop, with its own detector and recogniser), `images` (PNG frames), `screen` (primary monitor; feature `screen`) or `dxgi` (one monitor through DXGI Desktop Duplication, physical pixels, frames kept in memory; feature `dxgi`, Windows). The real sources take the `[models]` detector and OCR | `sim` |
| `--images DIR` | the PNG directory for `--source images` | none (required by `images`) |
| `--output N` | the output `--source dxgi` duplicates, in DXGI order (0 is normally the primary monitor); a rotated output is refused | `0` |
| `--input` | `dry-run` (record, never touch the OS), `native` (`enigo`; feature `native-input`, source `screen`) or `sendinput` (Win32 `SendInput`; feature `sendinput`, source `dxgi`) | `[engine] mode` (`dry_run`) |
| `--theme` | `light`, `dark`, `contrasting-wallpaper` (simulated desktop only) | `light` |
| `--session-id ID` | 1–64 visible ASCII characters, for reproducible output; with live input a fixed ID is refused at start (chapter 08 §8.4) | derived from the start time and the process ID |
| `--legacy` | also serve the legacy MCP profile 2025-11-25 (like `[mcp] legacy_enabled = true`) | off |
| `--observations N` (`demo` only) | 1–20 | 3 |
| `--plan-trace` (`demo` only) | also write one line per observation to stderr, a failed observation included: `ommatix-plan-trace` and a JSON object (schema `ommatix.plan-trace/1`) with why the planner chose that work, as counts and areas only; every field is defined [below](#the---plan-trace-line). No pixel, text or coordinate; never on stdout, and no MCP client can ask for it | off |

### The `--plan-trace` line

Each line is `ommatix-plan-trace ` and one JSON object on the same line (keys sorted). It comes from
the planner of the observation (Algorithm 1) and holds counts, areas and closed names only. **Areas
are in pixels of the frame and none exceeds the frame's.** A field marked *union* counts a pixel once
however many boxes cover it; *one box* is the area of a single rectangle. `null` means that the planner
did not get to measure the field (see "When it is `null` or empty").

| Field | Unit | Meaning |
|---|---|---|
| `schema` | text | `ommatix.plan-trace/1` |
| `observation_id` | number | the observation's position in this `demo` run, from 1 (as in `--timings`) |
| `outcome` | text | `ok`, or `error` when the observation failed (nothing was published) |
| `error_code` | text | the contract's error code of a failed observation (for example `CAPTURE_UNAVAILABLE`); `null` when `outcome` is `ok` |
| `work` | text | the plan's work: `full`, `regions` or `idle` (as in the observation record) |
| `full_refresh_reason` | text | the reason of a `full` plan (`no_committed_base`, `geometry_changed`, `closure_budget`, `too_many_regions`, `area_budget`, `experimental_baseline`, `adaptive_cost`); `null` otherwise |
| `frame_area_px` | pixels | the frame's area, width times height |
| `tile_size` | pixels | the side of a tile (`[engine] tile_size`) |
| `changed_tiles` | count | tiles that differ from the committed base; every tile when there was no base or its geometry differed |
| `pending_tiles` | count | tiles of this frame's grid still pending from a failed observation, changed or not |
| `dirty_tiles` | count | the tiles the plan keeps dirty: changed and pending, each once; the whole grid when a full refresh was decided before any region |
| `components` | list | one entry per 8-connected group of dirty tiles, in the planner's order, as it stood after the first closure over the last snapshot's evidence |
| `components[].tiles` | count | tiles in the group |
| `components[].tight_area_px` | pixels, one box | the box around the group's tiles, before the halo |
| `components[].padded_area_px` | pixels, one box | that box after the halo, clipped to the frame: the region **before** the closure |
| `components[].closed_area_px` | pixels, one box | the region **after** the closure |
| `components[].largest_support_px` | pixels, one box | the largest evidence box (a detected control, a word, an accessibility element, or a member of a relation) that the closed region overlaps; `0` when none |
| `regions` | list | the plan's final regions after merging and the last closure, in the plan's order |
| `regions[].area_px` | pixels, one box | the region |
| `regions[].components` | count | how many groups ended in this region |
| `regions[].pre_closure_area_px` | pixels, **union** | what the region was made of before any closure or merge: the union of those groups' padded boxes, an overlap counted once; at most `area_px` |
| `regions[].largest_support_px` | pixels, one box | as `components[].largest_support_px`, for the final region |
| `covered_area_px` | pixels, sum | the sum of the regions' areas, which the area budget compares; the regions do not overlap, so it is also their union |
| `budget_area_px` | pixels | `full_refresh_area_ratio` of the frame (`[engine]`): a threshold, at most the frame |
| `max_regions` | count | `[engine] max_regions`, the most regions a regional plan may have |
| `decided_by` | text | the check that made the plan a full refresh (the same names as `full_refresh_reason`); `null` for an idle or regional plan |
| `decisive_region` | index | for `area_budget`: the 0-based index in `regions` of the largest region (the first on a tie); `null` otherwise |

**When it is `null` or empty.** A failed observation publishes nothing, so its line carries only
`schema`, `observation_id`, `outcome` and `error_code`: every other field is `null`, and `components`
and `regions` are `[]`. A full refresh decided before any region exists (`no_committed_base`,
`geometry_changed`, `experimental_baseline`) has `components` and `regions` empty and
`covered_area_px` `0`; so has `closure_budget`, whose component that ran out of rounds leaves no
entry. `covered_area_px` and `regions` are filled once the regions are merged, so they are also filled
for `too_many_regions`. An idle plan has both lists empty.

To tell why a full refresh happened, compare a component's `padded_area_px` with its `closed_area_px`
and the frame: a small `padded_area_px` with a large `closed_area_px` and `largest_support_px` means
that the closure over a large evidence box made the region large; a `padded_area_px` that is already
large means that the change itself was large.

## Configuration file

The configuration file has the shape of
[`docs/thesis/plantillas/configuracion_mvp.toml`](../thesis/plantillas/configuracion_mvp.toml)
(`[engine]`, `[mcp]`, `[safety]`, `[models]`, `[cache]`; at most 64 KiB); without one, the
template's values apply, which deny actuation and redact values. No CLI flag loosens
`[safety]`. The file is checked strictly:

- **Refused** (the server does not start): unknown sections or keys, out-of-range values and
  values this build cannot honour.

  | Key | Accepted |
  |---|---|
  | `tile_size` | 8–1024 |
  | `halo_px` | ≤ 1024 |
  | `max_regions` | 1–1024 |
  | `full_refresh_area_ratio` | in (0, 1] |
  | `adaptive_min_regions` | 0–1024 (default `2`; a plan with that many regions or more is processed as a full refresh, reason `adaptive_cost`, [ADR-0030](../adr/0030-adaptive-full-or-regional-plan.md); `0` switches the rule off) |
  | `max_snapshot_age_ms` | ≥ 1 |
  | `verify_timeout_ms` | 0–5000 |
  | `verify_poll_ms` | 1–1000 |
  | `concurrent_stages` | a boolean (default `true`) |
  | `candidate_search` | `scan` (default, the reference) or `rstar` (experimental R*-tree, [ADR-0027](../adr/0027-candidate-enumeration-with-an-rstar-index.md); the same results) |
  | `max_message_bytes` | 4096–65536 |
  | `max_entries` | ≥ 1 |
  | `type_key_pause_ms` | 0–50 |
  | `type_boundary_pause_ms` | 0–250 |
  | `allowed_applications` | no blank entry |
  | `stop_file`, `window_pin_file`, `purge_file` | not blank |
  | `allowed_window_classes` | no entry that could never apply or that names the desktop, the taskbar or `applicationframehost.exe` |

  Values this build cannot honour: a `platform` other than `windows`, a `snapshot_policy` other
  than `strict`, a `profile` other than `2026-07-28` (the legacy profile is enabled with
  `legacy_enabled`), a `transport` other than `stdio` or `pipe`, `pipe` on a build without `broker-pipe`, off Windows or with `legacy_enabled`, a `pipe_name` or `grants_file` without `pipe`, `allow_destructive = true`,
  `allow_screenshots_to_client = true`, `[models] detector_path`, `detector_sha256`, `ocr_path`
  or `ocr_sha256` (weights are declared in the model manifest), a half-configured or malformed
  detector pin (below), and `[cache] persist = true`.
- **Enforced** (ADR-0025): `max_snapshot_age_ms` (default `10000`) bounds how old, on the
  engine's clock, the capture of the published snapshot and the accessibility read that
  confirms a target may be when an action is authorised. Past that age the action is refused
  with `STALE_SNAPSHOT` (observe again, never re-target): at the gate, simulated actions
  included, and again before every real input, including the keys of a two-phase `type`.
  A new publication does not renew an old accessibility read.
- **Optional, off by default** (`[safety] type_key_pause_ms`, `type_boundary_pause_ms`): with both
  at `0` the live `SendInput` actuator hands the whole text of a `type` to the system in one call.
  With either above zero it sends one call per character (a surrogate pair stays together), waits
  the first pause after every character that another follows and the second as well after white
  space or punctuation that more text follows, and before every character after the first checks
  again the operator's stop, the foreground window, the foreground application with keyboard
  focus and held modifier keys. A failed check ends the text there and the action is
  `indeterminate` (input delivered, snapshot spent), never retried. A paced `type` whose pauses
  add up to more than 30 s is **rejected** before anything is sent, as `LIMIT_EXCEEDED` with
  `next_step: reduce_request` (send less text per call), also as a dry run, and the snapshot is
  not spent. These keys change how the keys reach the application, not whether they may; no
  CLI flag or agent can set them. The effect was measured only in an agent-run exploratory
  session on one laptop, on one build of one application (see the measured profile below); it is
  not measured on any other application, nor by the dossier's supervised sessions, so leave them
  at `0` unless you are measuring it.
  **What a paced `type` costs.** The engine serves one request at a time, so it is held, and
  every other call of the session waits, for the whole delivery. The pauses alone are at most
  30 s (the bound above: 2048 characters, the longest `type`, at 14 ms each is 28.7 s; 600
  characters at 50 ms is 30 s). To that add the sends and checks of each character (not
  measured; tens to hundreds of microseconds each, about a second at most for 2048
  characters) and the timer's overshoot: each pause is one sleep (the boundary pause is added
  to the key pause, not slept separately), and a sleep may last up to one timer tick longer than
  asked, about 15.6 ms where the system timer is coarse. So the worst case, 2048 characters, is
  about 30 s + 1 s + 2047 × 15.6 ms ≈ 63 s; a sentence of 29 characters at 10 ms and 50 ms
  takes 0.53 s plus at most 0.44 s. The operator's stop is read before every character, so it
  takes effect within one pause (at most 300 ms) plus the overshoot. Between a check and the
  `SendInput` that follows it there is a window of tens to hundreds of microseconds (the
  checks themselves and the allocation of the events; not measured). It cannot be zero:
  Windows has no call that reads the foreground window and sends input atomically, so the
  foreground can change between any check and the send after it, as before the first key
  (chapter 08 §8.3).
  **A measured profile: one laptop, one application, not a validation.** In an agent-run
  exploratory measurement on one laptop, with one build of one application (Notepad 11.2609,
  whose text box is WinUI), a `type` sent as one burst (both keys at `0`) was corrupted after a
  word boundary. `type_boundary_pause_ms = 100` alone was clean for texts of about 30 characters
  or fewer (12 of 12 runs). `type_key_pause_ms = 20` with `type_boundary_pause_ms = 100` was
  clean for every text tried, 200 characters included (12 of 12 and 3 of 3 runs), at about
  41–43 ms per character against about 4. Pauses of 1–10 ms between characters, or of 5–20 ms
  after a boundary, did not cure it. The project's own test application needed none. These
  numbers are not a validation of the dossier and say nothing about any other application or
  build; the defaults stay `0`, and the operator chooses the values for the applications of a
  deployment.
  **When a check stops a paced `type`**, the action is `indeterminate` (some keys were sent) and
  its message names the check (the operator's stop; the foreground window; keyboard focus or
  the foreground application; a held modifier key or mouse button) and says how many characters
  of the text were sent of how many: a count, never the text.
  **What a paced `type` does not check again between characters.** The foreground window is
  compared by handle with the window the engine cleared just before the keys; the same window
  satisfies the application allowlist, the window-class scope and the window pin as it did then,
  so those are implied, as they stood when the text began. Not repeated: UI Automation focus on
  the target element (only the foreground application and the window that has keyboard focus
  are checked, so focus moving to another control of the same window is not caught); the window
  pin file (it is read once: re-pointing it during a text does not stop that text, use the
  stop); the window under the target point; and the snapshot's age (`max_snapshot_age_ms` is
  checked before the first key, and a paced `type` of up to 30 s can outlast it).
- **Accepted with no effect** (a note on stderr at startup): `actuation_enabled = true` with
  an input adapter that is not live.

`[cache]` may also turn on the icon resolver (Algorithm 3A) with six keys that go together:
`prototypes` (a JSON-lines file, relative to the configuration file, one
`{"label", "context", "grid"}` per line, where `grid` is the 9×8 greyscale crop as 72 values),
`prototypes_sha256` (the file's SHA-256: it is checked before the file is parsed, so a prototype
added after the operator reviewed it stops the server, SEC-06), `context` (the application the prototypes apply to; until S3 identifies the foreground
application, the operator names it), `gradient_tau` (1–255), `max_distance` and `min_margin`
(0–1). None has a default, because the thesis calibrates them on its corpus (H4); any of them
without the others is refused, and so is the whole file on any invalid line or more than
`max_entries` prototypes. Without them the startup note says that icon labels stay unknown.

`[models]` is empty by default: no model is loaded (`models_loaded: false`), the detector is
the flat-region finder and there is no OCR. With the `images`, `screen` or `dxgi` source it
can select:

| Key | Meaning |
|---|---|
| `detector_manifest`, `detector_manifest_sha256` | a manifest shaped like [`model_manifest.json`](../thesis/plantillas/model_manifest.json), with status `SELECCIONADO`, whose detector entry names the weights, their SHA-256 and the roles and affordances of each class; and the manifest's own SHA-256 (64 hex characters) |
| `onnxruntime_path`, `onnxruntime_sha256` | the ONNX Runtime library (`onnxruntime.dll`) and its SHA-256; keep it in a directory only the operator can write |
| `detector_execution_provider` | `"cpu"` (default) or `"directml"` (build feature `directml`); the manifest's `execution_provider` must list it. DirectML never falls back to the CPU: if it cannot be created, or any node would run on the CPU, the detector is refused |
| `directml_path`, `directml_sha256` | with `directml` only: the `DirectML.dll` loaded by absolute path before ONNX Runtime (never the copy in System32), and its SHA-256 |
| `detector_threads` | intra-op threads, `1`–`64`; `0` (default) lets ONNX Runtime choose the number of physical cores |
| `ocr` | `"none"` (default) or `"winrt"`, the OCR built into Windows |
| `ocr_language` | the BCP-47 tag of the OCR language, default `es-ES`; never replaced by another |

The four detector keys go together (build feature `onnx`); relative paths are relative to
the configuration file. The manifest, the runtime library and the weights are each checked
against their SHA-256 before anything is loaded, and a mismatch, a missing build feature or
an uninstalled OCR language stops the engine before any capture opens: nothing falls back to
another model or language. With `--source sim` the keys are ignored, with a note on stderr.
No detector is accepted for the product; the spike selected a candidate for integration and measurement (S0, [ADR-0009](../adr/0009-models-and-licences-decided-in-the-spike.md)).

## Accessibility and experimental options

`[models] accessibility = "uia"` adds UI Automation evidence fused with the visual path; it never reads a field value or replaces vision ([ADR-0017](../adr/0017-ui-automation-evidence-fused-with-vision.md)). The [canonical template](../thesis/plantillas/configuracion_mvp.toml) documents its time and element bounds. `action_freshness = "target_window"` stays off by default and needs the validation in [ADR-0035](../adr/0035-freshness-group-limited-to-occluders.md) before live use. `experimental_full_frame` is exclusively a research baseline ([ADR-0024](../adr/0024-observation-spans-and-a-switched-full-frame-baseline.md)).

## Contract and diagnostics

The MCP server exposes three tools, with the dossier's JSON schemas:

| Tool | Does |
|---|---|
| `observe_screen` | Observes the screen and returns a page of the new snapshot: `session_id`, `snapshot_id`, `geometry_epoch`, elements with `target_id`, `revision`, role, label and actionability, never coordinates; `query`, `limit` and a `cursor` bound to the snapshot; an optional `lease` (`acquire` or `release`) is accepted and does nothing on this single-agent server |
| `execute_action` | `click`, `type` or `scroll` on a `target_id` at an expected revision; dry run by default; returns `simulated`, `rejected`, `input_delivered`, `effect_observed` or `indeterminate` |
| `get_engine_metrics` | Mode, observations, rejected and delivered actions, pending regions, whether models are loaded |

Domain errors come back as tool results with `isError: true`, a `code`, `retryable` and a
`next_step`; run-dependent values travel in the result's `_meta`: stage timings under
`io.ommatix/timings` and whether the accessibility evidence is complete under
`io.ommatix/accessibility` (`observe_screen`), the stage timings of the action under
`io.ommatix/action_timings` (`execute_action`).

By default the executable serves one agent over stdio, and everything above is that path. A
broker that lets several agents share one engine under an input lease and per-client grants
exists in the MCP adapter, behind the proposed
[ADR-0039](../adr/0039-several-agents-through-one-engine-with-an-input-lease.md) and
[ADR-0040](../adr/0040-task-scoped-grants-narrower-than-the-local-policy.md). The executable
serves it over a local named pipe (proposed [ADR-0043](../adr/0043-local-named-pipe-transport-for-several-clients.md))
**only** on Windows, **only** in a build with `--features broker-pipe` and **only** with these
keys, all off or empty by default:

| Key | Meaning | Default |
|---|---|---|
| `[mcp] transport` | `stdio`, or `pipe`: `serve` runs the broker on the pipe and serves nothing on stdio; refused with `legacy_enabled` or `--legacy` | `stdio` |
| `[mcp] pipe_name` | the pipe's name after `\\.\pipe\`, 1–128 ASCII letters, digits, `-`, `_`, `.`; empty: `ommatix-` and the user's name, lower-cased, without other characters (`serve` and `attach` derive it alike). One engine per name: another name allows another engine, and the default is not isolated per user or per session (pipe names are one namespace for the machine) | empty |
| `[safety] grants_file` | The operator's file, with one `[[grant]]` per ticket hash. The broker reads it at each tool call for the ticket. A missing, invalid or non-regular file supplies no grant. Optional integers: `delivery_budget`, 0 to 4294967295 new live actions whose results report input, and `term_ms`, 0 to 9223372036854775807 milliseconds from admission. Optional list `action_kinds` of the exact names `click`, `type` and `scroll`: omission sets no kinds limit in that file; `[]` admits no new request by kind, including a dry run. An invalid form or name invalidates the entire file. An absent key sets no limit in the file. Each read can lower a connected client's ceilings, its action kinds included. The term is checked at a new live call's entry and does not interrupt an action already admitted. Keep the file on a local fixed disk. An open, metadata or handle-kind query, or read can block all clients for as long as the filesystem stalls. | empty: no ticket client has a grant |

Each agent's MCP host then starts `ommatix attach --config <file> [--ticket-file <file>]`, which
relays its stdio to the pipe and starts no engine. An agent without a valid grant observes
without values and delivers nothing. This has not been validated with a second local user, an
elevated process, a real MCP host or the MSVC toolchain; the steps, the grants file's form and
the exit codes of `attach`, with the conditions of its exit, and of `serve` when the pipe's
listener stops or the first instance of its name is refused with access denied (7; a name
another process already holds is the usual cause), are in the
[installation guide](../thesis/S4_INSTALACION_Y_REVERSION.md) §7.1.

See [operator control](live-input.md) for stop, purge and window scope.
