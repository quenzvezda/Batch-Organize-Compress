# Python-to-Rust porting milestones

The legacy Python app (`src/`) still has features the Rust engine (`src-rust/`) lacks.
This file orders the remaining port work. Behavior rules that already exist live in
[legacy-parity.md](legacy-parity.md) and still apply. In particular: plan before work,
never overwrite or auto-delete existing output, and keep Python only as the Pillow
worker.

Order is by value per effort. Milestones 5 and 6 are split into sub-milestones that
can each land as their own commit with tests.

| # | Milestone | Size | Status |
| --- | --- | --- | --- |
| 1 | Open source/destination folders | Small | Done (`5e19835`) |
| 2 | Live video progress and ETA | Small–medium | Done (`d378e5d`) |
| 3 | Restore video `creation_time` metadata | Medium | Not started |
| 4 | Shut down when the batch finishes | Medium | Done |
| 5 | Convert Off (copy-only) | Large | Not started |
| 6 | Auto-extract archives and password vault | Largest | Not started |

Features deliberately not ported:

- `_update_preset_default` rewrote the preset JSON to mark presets default. Rust passes
  `--preset <PresetName>` to HandBrakeCLI, so the preset file stays untouched.
- "Force Stop" maps to the existing **Stop & requeue**.

---

## 1. Open source/destination folders — done

Each folder field has an **Open** button, disabled while the folder does not exist.
Because the setup column is locked while a queue exists, the action bar offers
**Open output** when a batch is finished or paused. **Open logs** uses the same launcher.

## 2. Live video progress and ETA — done

`worker::parse_progress` reads the newest complete HandBrakeCLI
`Encoding: task N of M, P % (fps, avg fps, ETA)` line from the buffered converter
output. The engine sends a transient `Event::Progress` only when it changes, and never
checkpoints it. The UI adds the encoded fraction to the overall bar and shows percent,
pass, fps and ETA. An opt-in test runs a real encode:
`cargo test -- --ignored real_handbrake`.

Not covered: an overall batch ETA. HandBrake only estimates the current task, and
image and video durations are not comparable.

## 3. Restore video `creation_time` metadata

Legacy: `convert_video.py` reads `stream_tags=creation_time` with `ffprobe` before
encoding. After encoding it remuxes with `ffmpeg -c copy -metadata creation_time=…`.
Without this, converted videos lose their recording date. Images are already covered
because the Pillow worker keeps EXIF.

- Add `ffprobe`/`ffmpeg` paths to `Config` (serde default from PATH discovery, like
  HandBrakeCLI) and to **Advanced · conversion tools**.
- Read `creation_time` from the **source**, then remux the **staged** file into a
  second staging file inside the workspace. Replace the staged file atomically, still
  before publish. Never touch the source or a published output.
- A missing tag is not an error. A failed remux is a job failure that keeps the
  converted file for retry; do not silently publish an output without metadata.
- Also consider setting the output file's modified time from the source. The legacy
  app did not do this, so treat it as a separate, explicit option.
- Tests: an ffmpeg-generated clip with a known `creation_time` survives an end-to-end
  run (opt-in, like the HandBrake test). Add a unit test for the "no tag" path.

## 4. Shut down when the batch finishes — done

### Setting

`Config.shutdown` (`enabled`, `delay_minutes`; default off, 1 minute) is stored with
the session, so it survives pause/resume and restart. Sessions without the field load
with shutdown off. The delay is 1 to 1440 whole minutes (24 hours). The GUI input,
scan validation and `Command::SetShutdown` enforce that range. A restored session
holding a value outside it, for example 0 from an earlier build, is not refused:
`Command::Start` clamps the delay into range, records `shutdown_setting_clamped`
(WARN) and shows a notice.

Unlike the other setup fields, **Shut down when finished** stays editable while a
queue exists (running, pausing, paused or finished). Each edit sends
`Command::SetShutdown`. The engine stores the setting in the session, checkpoints it
and records `shutdown_setting_changed`. The change applies to the next finish only.
Once a shutdown is scheduled, the section is locked and says so: editing never
reschedules, and **Cancel shutdown** is the way out.

### Trigger

The engine schedules shutdown only when a running batch moves from Finalizing to
Finished. It shares the `completion_notified` claim with the completion sound: the
claim is checkpointed first, so scheduling is at most once per batch cycle. A restored
finished checkpoint is already claimed. **Retry failed** starts a new cycle. Production
runs `%SystemRoot%\System32\shutdown.exe /s /t <seconds>` through the `power::Power`
trait, which also supplies the clock and the boot time. Tests inject a fake and never
run the real command.

A finished batch with failed jobs still shuts down. The `shutdown_scheduled` event
records the completed and failed counts, at WARN level when any job failed.
`/t` above 0 implies `/f`. The setting, the banner and the close prompt warn that
Windows force-closes other apps, so unsaved work in them can be lost.

Intentional divergence from legacy: `src/main.py` called shutdown after its `finally`
block, so it also fired after a fatal error or a force stop. Rust never shuts down
after Stop & requeue, an engine error (including a failed finalization or cleanup),
a pause, or closing the app.

### Countdown, cancel and restart

After scheduling, the engine writes `pending-shutdown.json` beside the checkpoint
(normally `%LOCALAPPDATA%\BatchMover`) with `batch_id`, `scheduled_at` and `deadline`
as system times. It is written atomically like the checkpoint and is independent of
the batch checkpoint and workspace, so a new scan, cleanup or finished session does
not remove it. The GUI shows a banner with the local deadline, a countdown and
**Cancel shutdown** (`shutdown /a`).

| Cancel result | Banner and record | Event |
| --- | --- | --- |
| Exit code 0 | Removed; notice "Shutdown cancelled." | `shutdown_cancelled` |
| Exit code 1116 (`ERROR_NO_SHUTDOWN_IN_PROGRESS`) | Removed; informational notice that nothing was pending | `shutdown_not_pending` |
| Any other exit code or spawn error | Both kept; error shown, cancel can be retried | `shutdown_cancel_failed` |

On startup the engine reads the record. A deadline in the future restores the banner,
worded "Shutdown scheduled by Batch Mover for HH:MM, in …". Windows has no simple
documented query for a pending shutdown, and `shutdown /a` may have been run outside
the app, so the restored banner does not claim certainty. The record is removed when
the deadline has passed (at startup, or while the app keeps running past it), when
the system booted after `scheduled_at`, or when it is unreadable. Boot time is
`now − GetTickCount64()`. A full `shutdown /s` (without `/hybrid`) resets that counter.
Closing the window while a countdown is pending asks for confirmation. The prompt
says that Windows still shuts down and that the countdown appears again on the next
start.

The 1116 mapping comes from the documented Win32 error code. It is covered by a fake
in tests, not observed on a real machine, because running `shutdown /a` has side
effects. Changing the system clock while a record exists can make the deadline and
boot checks wrong.

## 5. Convert Off (copy-only)

Legacy: with Convert off, the whole input tree, **including non-media files**, is
copied before Re-organize/Rename. It must not require Pillow or HandBrake.

### 5a. Model and planner

- Add `convert: bool` to `Config` (serde default `true` so old sessions load) and a
  copy job kind, e.g. `Kind::Copy`, for files published unchanged.
- With convert off, the planner collects every file and keeps original extensions.
  Re-organize and Rename apply as in the parity table. Collision and no-overwrite
  checks run on the full plan before any work.

### 5b. Copy execution

- Copy jobs run in the engine without a subprocess: copy into staging, `sync_all`,
  then the normal publish path. That keeps pause/resume, checkpoints and requeue
  identical to conversion jobs.
- Preserve the source modified time on copies. Preserve other attributes only where
  the legacy app did (`shutil.copytree` keeps metadata via `copy2`).

### 5c. Fixture matrix

- Build fixtures for all eight Convert × Re-organize × Rename combinations listed in
  legacy-parity.md. Cover root-only media, multiple parents, deep children, Unicode,
  natural ordering, mixed media, non-media files, failures and name collisions.
  Compare the complete output trees against the Python modules, as the existing
  parent/child test does.

### 5d. UI

- Add a **Convert** toggle to the Conversion card. When it is off, disable JPEG
  quality, dimensions and preset, and show "Files are copied unchanged". The queue
  shows a COPY badge, and the Images/Videos tabs still filter by media type.

## 6. Auto-extract archives and password vault

Legacy (`extract.py`, `password_vault.py`, [auto-extract.md](auto-extract.md)):
`.zip/.7z/.rar/.tar*` archives in the input are extracted into per-archive folders in
a staging area. Each archive is tried with no password, then every vault password in
order. Failures are reported and the archive is skipped. The extracted tree then goes
through the normal pipeline. The vault is `config/archive_passwords.json` (plain-text
list, atomic save, created from the `.example` file).

### 6a. Tool discovery and settings

- Rust owns the subprocesses. Use `7z.exe` (7-Zip) for zip/7z/tar and `UnRAR.exe` for
  rar; the repo already ships `bin/UnRAR.exe`. Assess whether `7z.exe` alone covers
  RAR5 well enough to drop UnRAR.
- Add both paths to Advanced settings with discovery (bundled `bin/`, then
  `%LOCALAPPDATA%`, then PATH). Validate them through a real extraction test, not just
  an existence check.

### 6b. Password vault in Rust

- Read and write the same `config/archive_passwords.json` format, with atomic save and
  creation from the `.example` file, so both apps share one vault during the
  migration.
- UI: a collapsible **Archive passwords** section, shown when Auto-extract is on, with
  masked entries, add and remove.
- **Never** put passwords in diagnostics logs, checkpoints, error messages or process
  listings. Pass them to the tool through stdin or a switch that is not logged, and
  log only "attempt N of M".

### 6c. Extraction phase and planning

- Extraction runs before planning, inside the batch workspace (never in the input or
  output folder). The planner then plans from the source tree plus the extracted
  trees. Name each extracted folder after its archive, matching `_dest_name_for`.
- Decide how extracted files count for Re-organize/Rename parents (legacy: the archive
  folder acts as a first-level parent) and lock that down with fixtures.
- Archives themselves are not copied or converted.

### 6d. Password retry and failure reporting

- Per archive: no password, then each vault entry. Classify "wrong password" versus
  "corrupt or unsupported" from the tool's exit code. Stop retrying on corruption.
- A failed archive becomes a visible failed item (Failed tab, with a retry after
  adding a password) and does not block the rest of the batch.

### 6e. Pause, resume and recovery

- Extraction becomes checkpointed jobs, e.g. `Kind::Archive`, in the session. Pause
  waits for the current archive. Stop kills the extractor through the existing job
  object and removes its partial folder. Restore re-extracts unfinished archives.
- Planning for an archive's contents happens after it finishes. Define how a session
  grows its job list mid-batch, or extract everything first and plan once (simpler;
  recommended for the first version).

### 6f. Tests

- Fixtures for each format, encrypted and plain, wrong password, corrupt archive,
  Unicode names and an archive next to loose files. Add an opt-in end-to-end test that
  needs the real tools, plus an assertion that no password appears in logs or the
  checkpoint.
