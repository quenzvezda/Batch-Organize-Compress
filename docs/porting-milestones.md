# Python-to-Rust porting milestones

The legacy Python app (`src/`) still has features the Rust engine (`src-rust/`) lacks.
This file orders the remaining port work. Behavior rules that already exist live in
[legacy-parity.md](legacy-parity.md) and still apply. In particular: plan before work,
never overwrite or auto-delete existing output, and keep Python only as the Pillow
worker.

Order is by value per effort. Milestone 6 is split into sub-milestones that
can each land as their own commit with tests.

| # | Milestone | Size | Status |
| --- | --- | --- | --- |
| 1 | Open source/destination folders | Small | Done (`5e19835`) |
| 2 | Live video progress and ETA | Small–medium | Done (`d378e5d`) |
| 3 | Restore video `creation_time` metadata | Medium | Done (`6078ca8`) |
| 4 | Shut down when the batch finishes | Medium | Done (`6c58d46`) |
| 5 | Convert Off (copy-only) | Large | Done |
| 6 | Auto-extract archives and password vault | Largest | Not started |

Features deliberately not ported:

- `_update_preset_default` rewrote the preset JSON to mark presets default. Rust passes
  `--preset <PresetName>` to HandBrakeCLI, so the preset file stays untouched.
- Legacy "⚡ Force Stop" is **⏹ Force stop** again, with a confirmation naming the file
  like legacy had. It is the engine's existing Stop & requeue (`Command::StopAndRequeue`,
  logged as `stop_requeue`); only the label changed.

Known issues to fix separately (not part of a milestone):

- The UI shows Windows extended-length paths with their `\\?\` prefix, e.g. the
  **Video preset** field and the queue's **File details** (`\\?\E:\...\input\...`).
  The session config stores `input`, `output` and `preset` in that form. Display
  paths without the prefix; decide whether the stored form should change too.
- HandBrakeCLI and Python are not validated at scan time. Only ffprobe and ffmpeg are,
  and only when the batch has videos (milestone 3). Validate them the same way, by
  running the tool before any folder is created, so a wrong path does not surface
  only when the first job starts.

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

## 3. Restore video `creation_time` metadata — done

### Why a remux is needed

HandBrakeCLI 1.8.1 has no metadata passthrough option. A source tagged
`creation_time=2021-06-15T08:30:00.000000Z` at format and stream level, encoded with
the app's exact command and a bundled preset, came out with the encode time at format
level and on the video and audio streams. All bundled presets write `av_mp4` with the
first audio track only, no subtitles and no web optimization (`Optimize: false`, or
`Mp4HttpOptimize: false` in the two older exports). Images are already covered because
the Pillow worker keeps EXIF.

### Settings

`Config.ffprobe` and `Config.ffmpeg` are discovered like HandBrakeCLI (inherited PATH
plus the Windows user/machine PATH entries) and editable under **Advanced · conversion
tools**. Sessions without the fields load with the discovered tools. When a scan finds
at least one video, the engine runs `<tool> -version` for both and refuses the scan if
either fails, before any folder is created. A missing tool therefore shows up before
hours of encoding, not after. HandBrakeCLI and Python are still not checked at scan time.

### Behavior

1. Before HandBrake starts, the engine reads the **source** with
   `ffprobe -select_streams v:0 -show_entries format_tags=creation_time:stream_tags=creation_time -of json`.
   The format tag wins; the first video stream's tag is the fallback. The value is
   stored in the job (`Job.creation_time`, checkpointed) exactly as ffprobe printed it,
   without reformatting or time zone conversion. Nothing is written next to the source.
2. No tag: not an error. The encode is staged and published as HandBrake wrote it.
3. ffprobe fails on the source: the job fails before encoding, because the app cannot
   tell whether the output would lose a tag.
4. With a tag: when HandBrake exits, the job moves to `Step::Metadata` and ffmpeg starts
   at once on the staged encode, writing a second staging file in the same `converted`
   folder:
   `ffmpeg -n -i <job>.mp4 -map 0 -map -0:d? -c copy -metadata creation_time=<value> <job>.remux.mp4`.
   Other metadata is copied (`-map_metadata 0` is the default) and the MP4 muxer writes
   the value at format level and on every stream. `-map 0` keeps every audio and video
   track if a future preset has more. Data tracks are excluded: HandBrake stores
   chapters as a text track that ffmpeg reads as `bin_data`, and with `-map 0` alone the
   muxer both copied it and rebuilt it from the chapter list, giving two chapter tracks.
   With the exclusion the chapters appear once (checked with a two-chapter source).
   When `PresetList[0]` of the preset has `Optimize: true` (or the older key
   `Mp4HttpOptimize: true`), the remux also gets `-movflags +faststart`. Without it the
   MP4 muxer writes `moov` after `mdat` and would undo a web-optimized encode. The
   preset is read when the remux starts, so a retry follows the preset as it is then.
5. After ffmpeg exits, the engine checks that the remuxed file carries the value. MP4
   stores whole seconds, so RFC 3339 values are compared to the second; any other value
   only has to be present. It then replaces the staged encode with a same-folder rename
   (an atomic replace on NTFS). Only then is the job Staged; publication is unchanged.
6. The remux belongs to the current file: **Pause** waits for it.

The job step (`Job.step`: `Convert` or `Metadata`) is persisted in the checkpoint, so
it survives pause, Force stop and an app restart. Older sessions load as `Convert`.

### Failure and retry

| Situation | Result |
| --- | --- |
| The preset cannot be read, ffmpeg cannot start, exits non-zero or writes an empty file, or the tag check or replace fails | Job Failed. The encode stays in staging, the partial `.remux.mp4` is removed, `step` stays `Metadata`. The output is never published. |
| **Retry failed** or resume of a `Metadata` job | The kept encode is checked (exists, not empty, ffprobe reads it). If it is usable, only the remux runs; HandBrake is not started. |
| Kept encode missing, empty or unreadable at that point | Logged with the reason, then a full re-encode that reads the source tag again. |
| ffprobe itself cannot run at that point | The encode is not judged: the job fails again and the encode stays. |
| **Force stop** during the remux | ffmpeg is reaped, the partial `.remux.mp4` removed and the encode kept. The job is Pending with the `Metadata` step, so Resume runs only the remux. Closing the app does the same. |
| Crash or restart during the remux | The checkpoint says Running/`Metadata`; on load it becomes Pending/`Metadata` and only the remux runs. A crash between HandBrake exiting and that checkpoint re-encodes. |
| **Edit setup** | The workspace is discarded, so every job goes back to `Convert`. |

Force stop during the encode itself behaves as before: the partial encode is
removed and the job encodes again.

### Keep original modified time

**Keep original modified time** (`Config.keep_modified_time`, off by default; older
sessions load with it off) is in the **Output organization** card and locked with the
rest of the setup. It applies to images and videos. Right before publication the staged
file gets the source's modified time recorded at planning, which dispatch already
verified unchanged. Publication hard-links that same file, so the output has the time
from the moment it appears. A unit test confirms this for the file and for its
directory entry, which is what Explorer lists. A failure to set the time is a warning,
not a job failure: the output is published with its conversion time and a notice is
shown. The legacy app had no such option.

### Intentional divergence from legacy

- Legacy read only the `v:0` stream tag. Rust reads the format tag first.
- Legacy wrote `<source name>.txt` next to the source and deleted it afterwards, which
  could overwrite or delete a user's file of that name. Rust keeps the value in memory
  and in the checkpoint.
- Legacy treated a failed metadata apply as a non-fatal warning and kept the output
  without the tag. Rust fails the job, keeps the encode and never publishes without it.
- Legacy used ffmpeg's default stream selection. Rust maps all streams except data.

### Tests

Unit tests use a fake `metadata::Media` (the ffprobe/ffmpeg seam): tag found and
remuxed in staging before publish, Pause waiting for the remux, no tag (no remux, no
failure), format versus stream fallback, ffprobe failure before encoding, remux failure
with the encode kept, retry running only the remux (HandBrake is never started), a
missing kept encode falling back to a full encode, a broken ffprobe at retry keeping
the encode, Stop & requeue (Force stop) during the remux, the step surviving a checkpoint round
trip, the scan-time tool check, the modified time option on and off, and a failure to
set it, and `-movflags +faststart` present only for a web-optimized preset. Opt-in tests
run the real tools on an ffmpeg-generated clip: with a tag, without a tag, and with a
temporary copy of the bundled preset set to `Optimize: true`, where `moov` must precede
`mdat` in the output (and follow it with the bundled preset). Run them with
`cargo test -- --ignored real_handbrake`.

Known limitations (documented, not fixed):

- Videos that a build from before this milestone already staged are published
  without a remux. Their source was never read, so the app cannot know whether a tag
  was lost. Videos that were still pending or converting are read and remuxed normally.
- ffprobe and ffmpeg paths, like the other tool paths, can only be changed through
  **Edit setup**. That discards the workspace, so kept encodes are encoded again.
- The remux shows no progress. For a large file on a slow disk it can take a while.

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
after Force stop, an engine error (including a failed finalization or cleanup),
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

## 5. Convert Off (copy-only) — done (uncommitted)

### Setting

`Config.convert` is on by default; sessions without the field load with it on. The
**Convert** checkbox heads the Conversion card and is locked with the rest of the setup
while a queue exists. When it is off, JPEG quality, the dimensions and the video preset
are disabled, the card says "Files are copied unchanged", and **Keep original modified
time** shows as checked and disabled, because copies always keep it. Quality and
dimensions are not validated while Convert is off.

### Planning

- The planner takes every regular file below the source, whatever its extension, as a
  `Kind::Copy` job that keeps its name and extension, except the system files below.
  Links are skipped, as for conversions. A source without any file to copy is refused
  ("No files found in the source folder"); see the decisions below.
- Re-organize and Rename follow the parity table unchanged, and non-media files take
  part like media: they share the per-directory Re-organize counter and the per-parent
  Rename counter, so a text file can become `Album 3.txt`. The extension is split as
  Python `os.path.splitext` splits it: `README` and `.hidden` have none (`Album 1`,
  `Sub_2`), `a.tar.gz` keeps `.gz`.
- Natural order now follows natsort's default key, which the legacy modules use: digit
  runs compare as numbers, other text by code point, case-sensitively, and spaces count.
  The `natord` crate used before skipped whitespace, so `notes.txt` sorted before
  `notes 2.txt`, unlike legacy. This also corrects the numbering of conversions. Not
  mirrored: natsort's NFD normalization (an accented name such as `é…` can number
  differently next to unaccented ones) and non-ASCII digits. Names with equal keys
  (`a01`, `a1`) fall back to plain order, where natsort keeps the listing order.
- Checks on the full plan, before any folder is created: two outputs with one name
  (case-insensitive), a file output named like a folder that another output or an empty
  folder needs (new, and applied to conversions too), any existing output path (no
  overwrite), and a file where an empty folder goes.
- No tool is needed. The scan runs no tool check, because a copy batch has no video job,
  and no job starts Python, HandBrake, ffprobe or ffmpeg. Their paths may be empty or
  invalid.
- Copies stage as `converted/<job UUID>.copy`.

### Empty folders

Legacy `copytree` copied empty folders, and legacy Re-organize then removed empty
child folders. Rust matches that; nothing in it conflicts with planning first or with
no-overwrite, because creating a folder never replaces anything.

| Re-organize | Empty folders in the output |
| --- | --- |
| Off | Every input folder without a copied file, at any depth, including a first-level one. Only the deepest are listed; creating them creates their parents. |
| On | First-level folders without any copied file below them. `remove_empty_subfolders` kept the parent albums and deleted every child folder once its files had moved up. |
| Convert On | None. Legacy conversion wrote media files only, so no folder stayed empty. |

The folders are planned into `Session.folders` (older sessions load with none). In
Finalizing, after every file, the engine creates them one per tick, like file
publications, and removes each entry once it exists, with a checkpoint. An existing
folder is reused, as existing output folders already were. A file in its place refuses
the scan, or pauses finalization if it appeared after the scan, the same way a
conflicting file output does. Folder modified times are not copied.

A folder whose only content is skipped system files counts as empty, so it is still
created and the folder structure is kept. The result equals what legacy would produce
from the same source without those files, which is what the fixture matrix compares.

### Execution

- A copy job runs in the engine's process slot without a subprocess:
  `worker::Conversion` now holds either a process or a copy on a worker thread, with
  the same `done`, `progress`, `finish` and `stop` calls. The engine loop keeps handling
  commands while a large file copies. The worker reads in 1 MiB buffers and checks a
  stop flag between them.
- When the last byte is written, the worker checks that the staging file has the
  planned size and that the source still has the size and modified time recorded at the
  scan, gives the staging file the source's modified time, and runs `sync_all`. The job
  is then Staged and goes through the normal publication: dispatch check, Finalizing,
  no-overwrite hard link, checkpoint, staging removal.
- The modified time is kept always, independent of **Keep original modified time**,
  because legacy `copy2` kept it. It is set when the copy ends (a failure fails the job)
  and set again just before the hard link by the code path of that option (a failure
  there is a warning, as for the option).
- No `creation_time` step: the bytes are unchanged, so the tag is too.
- Progress uses the existing `Event::Progress`: one task, the copied share in tenths of
  a percent, and an estimate after the first second, without fps. The queue shows
  "Copying 42%", the progress line "Now copying …", and **Pausing… 42%** works as for
  videos. A small file finishes before the first update.
- **Pause** waits for the current copy. **Force stop** sets the stop flag and waits for
  the worker to close the staging file (at most one buffer), then the engine removes the
  partial file, the job becomes Pending and the batch Paused. Closing the app does the
  same. After a crash the job is Running in the checkpoint, loads as Pending and copies
  again from the beginning.
- A copy fails when the source changed since the scan or during the copy, cannot be
  read, or the staging file cannot be written. **Retry failed** copies it again. An empty
  source is a valid copy; conversions still reject an empty result.

### UI

The queue shows a green COPY badge and the labels Copying and Copied. The Images and
Videos tabs filter copies by extension, with the converter lists (`png jpg jpeg bmp
gif`, `mp4 avi mov mkv`); other copied files appear under All files only. The progress
line adds "N empty folder(s) to create" while folders are pending, and, after a scan
that left system files out, "3 system files skipped (desktop.ini, Thumbs.db)", whose
tooltip lists the first 20 paths. The Force stop window offers **Keep copying**.

### Intentional divergence from legacy

- Legacy finalization deleted output entries with the same names before moving the
  results in. Rust refuses the scan instead, as for conversions.
- Two files that Re-organize maps to one name (`a_b/x.txt` and `a/b/y.txt` both become
  `a_b_1.txt`): legacy `shutil.move` fell back to an overwriting copy and lost one file.
  A file that Rename gives the name of an existing folder: legacy `os.rename` raised
  midway and left the batch half renamed. Rust refuses both at scan time.
- A copy that failed in legacy `copytree` raised after the remaining files were copied
  and aborted the run before Re-organize, Rename and the move, so nothing reached the
  output. Rust publishes the other files. Numbers are fixed at planning, so the failed
  file leaves a gap that **Retry failed** fills; legacy conversion failures renumbered
  the remaining files instead.
- Legacy `copytree` followed links to files and folders and copied their targets. Rust
  skips links, as its conversions always did.

### Decisions

- **System files are skipped.** `desktop.ini`, `Thumbs.db`, `ehthumbs.db` and
  `.DS_Store`, matched by name in any letter case (`model::SYSTEM_FILES`, the only
  list), are not planned, not copied and take no Re-organize or Rename number. Legacy
  copied them like any file, so with Rename they became for example `Album 2 4.ini` and
  `Album 2 2.db` (with Re-organize `._4.ini`): a renamed `desktop.ini` customizes no
  folder, `Thumbs.db` is only a thumbnail cache, and both shifted the numbers of the
  media in that album. The skipped paths are stored in `Session.skipped` (older
  sessions load with none), logged as `system_files_skipped` and shown in the queue.
  Converting is unchanged: these files are not media, so they were never planned.
- **File attributes are not copied.** Legacy `copy2` (Python 3.12 on Windows) also kept
  the read-only, hidden and system attributes. Rust keeps the bytes and the modified time
  only. A read-only staging file would block removing its link after publication and the
  workspace cleanup, and outputs are meant to be edited.
- **A source with only empty folders is refused.** Legacy produced an output of empty
  folders; Rust refuses the scan, because there is no file to copy. Empty folders are
  only created alongside copied files.

### Tests

- Planner: every file planned with its extension and `Kind::Copy`, no tool paths
  needed, non-media files sharing the Rename counter, system files skipped in any case
  without using a number (a folder holding only them kept as empty, converting
  unchanged), a source without files refused,
  empty folders with Re-organize off and on (none when converting), file/folder
  collisions, an existing file blocking an empty folder and an existing folder reused,
  `splitext` extensions in Re-organize names, and the natsort order of a reference list.
- Worker: byte-for-byte copy larger than one buffer, an empty file, the modified time,
  a source changing during the copy, and Stop ending a slow copy within two seconds
  with progress reported and the partial file closed.
- Engine: a copy batch planned and run with ffprobe/ffmpeg checks that would fail and
  tools that do not exist (bytes, modified times, empty folder, workspace cleanup,
  `job_started` without PID or executable); Pause waiting for a copy; Force stop
  during a copy with progress events, partial removal and resume; a failed copy retried
  after the source is restored; a file that appears in place of an empty folder pausing
  finalization. Model: sessions without `convert`, `folders` or `skipped`, and the
  case-insensitive system-file match.
- UI: COPY badge, media-type filtering, labels and the skipped-files note.
- `tests-rust/pipeline.rs`, `convert_reorganize_rename_matrix_matches_the_legacy_modules`:
  all eight Convert × Re-organize × Rename combinations on one fixture with root files,
  parents `Album 2` and `Album 10`, deep children, CJK names (`女巫`, `子`, `空`), natural
  ordering (2 < 10, `notes 2` < `notes 10` < `notes.txt`), images and videos, non-media
  files including `README`, `.hidden` and `a.tar.gz`, system files (`desktop.ini`,
  `Thumbs.db`, `.DS_Store`, `EHTHUMBS.DB`) beside other files and alone in a child and a
  first-level folder, and empty folders. The reference is the legacy pipeline run by
  Python on a copy of the fixture without the system files: `copytree` or the legacy
  collection and naming with the bytes copied in place of conversion, then the real
  `reorganize_files` and `rename_files`. Rust runs on the full fixture. Convert On
  compares the planned tree. Convert Off scans through the engine (checking the
  `system_files_skipped` record), runs the copy batch and compares the complete output
  tree (files, contents and empty folders) and every file's modified time, first with
  one copy failed and then after **Retry failed**.
- `matrix_name_collisions_are_rejected_before_any_work`: the conversion, Re-organize and
  Rename collisions above, with the legacy outcome (a lost file or a crash) checked.

Known limitations:

- Folder modified times are not copied.
- A copy stalled on a slow or disconnected drive delays Force stop until the current
  read or write returns.
- The queue lists files only; empty folders appear as a count.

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
