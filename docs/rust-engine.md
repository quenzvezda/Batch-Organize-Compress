# Rust desktop application: first working slice

The native GUI uses egui/eframe. A dedicated Rust engine thread owns the session,
job states and converter process handles. The GUI sends commands and receives
snapshots; it never mutates an active session. No rust-anything dependency is used.

Structured local diagnostics and the user-operated investigation workflow are
documented in [debugging.md](debugging.md). Use Open logs in the GUI and
`scripts/query-logs.ps1` for a bounded, filtered timeline rather than dumping logs.

## Run the compiled application

Open `Batch Mover.exe` beside the README. Normal launches require no Cargo, Rust
compiler, terminal or batch file, and no Python: images are converted inside the app
(see [image-conversion.md](image-conversion.md)). HandBrakeCLI, ffprobe and ffmpeg are
still external conversion dependencies for videos, and 7-Zip (`7z.exe`) extracts
archives when Auto-extract is on. Executable discovery checks the inherited PATH
and Windows user/machine PATH registry entries without changing the environment.

To rebuild the executable after source changes, use `start-rust.bat --build`
(requires the Rust MSVC toolchain and linker). This copies the release binary to
`Batch Mover.exe`. `start-rust.bat` also opens that copy when present. For development:

```powershell
cargo run --bin batch-mover
```

The batch launcher refreshes PATH for its child process and resolves Cargo from
`CARGO_HOME`, PATH, or the standard user `.cargo/bin` installation. This handles
Explorer inheriting an older PATH than a newly opened PowerShell. Run
`start-rust.bat --check` to verify Cargo discovery without building or opening the GUI.

Select separate source/destination folders in the setup sidebar, adjust settings,
then Scan folders. Review the queue and press Start. Queue filters select
images, videos or failed jobs; selecting a row shows paths and error details.
Executable paths can be changed under Advanced. Video jobs use the first named preset in the chosen
HandBrake JSON. Images become JPEG and videos become MP4. With **Convert** off, every
source file is copied unchanged instead (see Convert Off below).

Before scanning, input must be an existing accessible folder and both paths must
be absolute, valid, non-overlapping folders. A missing output displays an English
Yes/No confirmation before creation. A non-empty output also asks Yes/No and states
that existing files will not be overwritten or deleted. No cancels without creating
directories or starting conversion. Yes is scoped to the reviewed paths, which are
checked again before preparing the queue. All planned file/folder conflicts are
rejected before conversion; non-conflicting files in an existing output are kept.
Missing/unavailable drives, invalid Windows names, input/output file paths, blocked
subfolder ancestors and linked output subfolders escaping the destination are rejected.

Defaults are relative to the running executable. Cargo development builds detect
their checkout at runtime. If no adjacent preset exists, an embedded default is
written to `%LOCALAPPDATA%\BatchMover`. HandBrakeCLI, ffprobe and ffmpeg must be
installed separately. This is a compiled application, not yet an installer bundling all
external media tools.

## Ownership and recovery

- Rust discovers and naturally sorts inputs, plans output paths, detects filename
  collisions, and preserves first-level parent albums when Re-organize is enabled.
  Child folders are flattened inside each album. Rename numbers direct album files
  from 1 per parent; root files and nested files without Re-organize keep their names.
  Sources are preserved. Natural order follows natsort's default key, as the legacy
  modules sort. All eight Convert/Re-organize/Rename combinations are compared against
  the actual legacy Python Re-organize/Rename functions using disposable fixtures.
- Images are converted in the app by `image_convert::convert` on a worker thread in
  the converter slot, like a copy: decode, Pillow-compatible RGB conversion and
  `thumbnail` resize, JPEG with the source's EXIF, written only to the supplied staging
  file and flushed. Details and the measured parity with the former Pillow worker are in
  [image-conversion.md](image-conversion.md).
- Rust invokes HandBrakeCLI directly with the supplied input, staging path and
  named preset. Separate threads continuously drain its stdout and stderr into a
  bounded diagnostic buffer so a full pipe does not block encoding.
- **Pause** enters Pausing, finishes the active conversion (including the date
  remux), writes its checkpoint, then enters Paused. No new job is scheduled in that
  state. Nothing is lost.
- **Force stop** (engine command `StopAndRequeue`, logged as `stop_requeue`) asks for
  confirmation, then terminates/reaps the process (or, for an image or a copy, stops the
  worker thread after its current step or buffer), removes its partial staging file and
  requeues the job; the batch becomes Paused. Normal window close performs the same
  cleanup and saves.
- Windows converters are assigned to a kill-on-close Job Object. This closes the
  process group if the owning host exits. There is still a short spawn-to-assignment
  window; this first version does not claim atomic process creation/assignment.
- The checkpoint is `%LOCALAPPDATA%\BatchMover\rust-session.json`, separate from
  legacy Python sessions. An existing checkout `sessions/rust-session.json` is
  retained for compatibility. Each update flushes a temporary file and replaces the checkpoint.
  Interrupted jobs restart from their beginning. Completed jobs remain completed.
- New sessions (schema 2) stage conversions and copies in a sibling workspace:
  `<output parent>/.batch-mover-temp/<session UUID>/converted`. Auto-extract unpacks each
  archive into its own `extracted/<job UUID>` folder in the same workspace (see Auto-extract
  archives below). A session/output ownership marker is checked
  before recursive cleanup. Other batches and source folders are never removed.
- Converted files have a Staged state. Output publication begins only after all
  pending conversions have been attempted, in the explicit Finalizing phase.
  Publication is recoverable per file, not one atomic transaction for the whole batch.
- Output publication uses a same-volume hard link that refuses to overwrite an
  existing output. Staging remains linked until completion is checkpointed, allowing
  recovery from a crash between publication and checkpoint. Output storage must
  support hard links (for example NTFS). Power-loss durability across filesystem
  metadata updates is not guaranteed.
- Successful batches clean the complete owned workspace, including both temporary
  areas. Pause/ordinary close preserves staged data. Failed batches retain temporary
  data for Retry failed; Edit setup or a new scan discards the old owned workspace.
  Cleanup errors are reported, not silently ignored. Version-1 checkpoints retain
  their recorded destination paths and use conservative known-file cleanup.
- Source size/modification time is checked before dispatch. This is a lightweight
  change check, not a content hash or a lock against external modification.

## Chinese, Japanese and Korean names

egui's bundled fonts have no CJK glyphs. At startup the GUI appends Windows fonts from
`%SystemRoot%\Fonts` as fallbacks after them: Microsoft YaHei UI (`msyh.ttc`) for Han and
kana, or Yu Gothic UI / MS PGothic when it is missing, then Malgun Gothic (`malgun.ttf`)
for Hangul. Latin text keeps its look. YaHei covers kana and all common Han characters, so
a Chinese or Japanese name renders in one font, with Chinese glyph variants for some
kanji. The two files (about 33 MB) are read once and kept in memory. A missing font is
skipped and recorded in the `fonts_loaded` log event; those characters then show as boxes.
No font is bundled.

## Conversion queue

The queue opens on an overview with one row per first-level parent of the plan: each
first-level source folder, each archive, and **Root files** for the files directly in the
source folder (only when there are any). An archive's extraction and the files extracted
from it are one row, named after the archive's folder with an ARC badge: it shows
**Extracting 42%** while 7-Zip runs, then its files' progress, or its failure (e.g.
**Password required**). Rows follow the natural order of their names, as the plan does,
with Root files last, and keep their place while the batch runs; an archive extracted
again after Start (Retry failed) keeps its row and gains its files. Each row has its badge
(DIR, ARC, ROOT), the name, where its files go, a small progress bar, `done/total`
(converted or published files), a status chip (Pending, Extracting N%, Extracted,
Converting, Copying, Paused, Converted/Copied while finalization still has to publish
them, Done, Needs attention, or the archive's failure) and the failed count. The row that
holds the running file is highlighted, with a spinner beside its chip; the open group's
header and the running file's row in a group show the spinner too, and so does "Now
converting …".

The active row does not blink between two files. The engine reports a finished file in
the same snapshot as the start of the next one (it starts the next job before it
publishes, so the GUI never receives a running batch with nothing running; before, that
gap lasted a whole checkpoint save, about 120–220 ms with 300 files, longer than the GUI's
100 ms repaint). The GUI also holds the activity across any snapshot that still has such a
gap (a file that fails to start, one already published before a crash, later parallel
workers; `groups::Activity`): the file that ran last stays named in "Now converting …"
until the next one starts, and its group stays highlighted with its Converting/Copying
chip while it has pending files, until a file of another group starts. All of it ends
when the batch pauses, finishes or stops, or nothing is left to run. The spinners turn
only while the batch runs or is pausing, at about 30 frames a second and only while
visible; paused, finished or idle, the window repaints at its usual 100 ms. Status chips
and counts sit in fixed columns (counts right-aligned, a reserved spinner slot), so rows
keep their height and nothing moves when a status or count changes.

Clicking a row opens that group: a breadcrumb `‹ All folders / <name>` (Esc and the mouse
back button go back too), the group's status, a summary such as `118/240 · 2 failed`, and
an output preview, `→ Album A 1..100.jpg` with Rename (with the extensions when they
differ, and how many files in subfolders keep their names), otherwise the destination
folder. Below it are the group's file rows and File details as before; an archive group
lists the archive itself first, so its error and attempts stay one click away.

The Images, Videos and Failed tabs keep their global counts. In the overview they choose
the groups shown and what each row counts (Failed lists only groups with failures, with
their failed count); in a group they filter its files. **Show current**, beside "Now
converting …", opens the running file's group, selects the file and scrolls to it, and
switches to All files when the current tab hides it.

The groups are built once per engine snapshot (`groups::Overview`, linear in the number of
jobs), not per frame; progress events only move the active row. Both lists draw only the
visible rows (`ScrollArea::show_rows`), so queues with thousands of files scroll smoothly.
The open group is remembered by name across snapshots and closes when it disappears (Edit
setup, a new scan). Per-group actions (retry the failed files of one folder, open its
output folder) are planned for later.

## Batch controls

The action bar shows only the buttons that apply to the current state. Each has a
tooltip, also while it is disabled.

| State | Buttons (left to right) |
| --- | --- |
| No queue | Restore queue (when a checkpoint exists), **Scan folders** |
| Ready | ✏ Edit setup, **▶ Start** |
| Running | ⏹ Force stop, **⏸ Pause** |
| Finalizing | **⏸ Pause** |
| Pausing | ⏹ Force stop, disabled **⏸ Pausing… 42%** (the current video's progress; images show no percent) |
| Paused | 🗁 (Open output folder), ↻ Retry failed (when jobs failed), ✏ Edit setup, **▶ Resume** |
| Finished | Restore queue, 🗁, ↻ Retry failed (when jobs failed), **Scan folders** |

**Pause** finishes the current file, including the recording-date remux, then pauses;
nothing is lost. **Force stop** discards the current file now. It first asks in an
in-app window that names the file and its progress, e.g. *Force stop ORGE_女巫 (4).mp4
at 42%?*, with **Force stop** and **Keep converting**. Escape or a click outside keeps
converting. During the remux the window says the encode is kept and only the date
restore runs again. If the file finishes before the answer, nothing is stopped and a
notice says so. The icons come from egui's bundled emoji/icon fonts, so no extra
system font is needed.

## Completion sound

The setup sidebar includes Play sound when batch finishes, a repeat count (1–10),
and Test sound. The old `Complete.wav` is embedded in the executable. Windows audio
plays on a separate worker thread; conversion and GUI handling do not wait for it.
Sound settings are captured when scanning the batch and restored with its checkpoint.

The engine requests notification after finalization/cleanup, once per batch cycle,
including a completed batch with failed jobs. Pause, individual file completion,
fatal engine errors and restoration of a finished checkpoint do not trigger it.
Retry failed starts another notification cycle. A checkpoint marker is committed
before queuing sound, giving at-most-once scheduling: a crash in that small window
can lose a notification rather than replay it after restart. Closing the application
cancels remaining repetitions and waits for the currently playing clip to return.

Playback errors appear in the UI/logs and do not change completed conversion results.
The queue is bounded; a busy sound worker reports a skipped request rather than
building an unbounded audio backlog. Non-Windows playback is not implemented.
Automated tests use an injected audio backend without making audible sound; use
Test sound to verify the local output device and volume.

## Shutdown when finished

**Shut down when finished** in the setup sidebar runs `shutdown /s /t <seconds>` once
after a running batch finishes, including a batch with failed jobs. The delay is
1–1440 minutes. It never runs after Stop, an engine error, a pause, closing the app or
restoring a finished checkpoint. The setting stays editable while a queue exists and
applies to the upcoming finish. A banner shows the countdown and **Cancel shutdown**
(`shutdown /a`). The pending shutdown is kept in `pending-shutdown.json` beside the
checkpoint, so the countdown returns after an app restart. Windows force-closes other
apps when the delay ends. The behavior, the restart rules and the divergence from
legacy are described in
[porting-milestones.md](porting-milestones.md#4-shut-down-when-the-batch-finishes--done).

## Video recording date and modified time

HandBrakeCLI 1.8.1 replaces `creation_time` with the encode time. Before each encode the
engine reads the source's tag with ffprobe (format first, then the first video stream)
and stores it in the job. After a tagged video is encoded, ffmpeg remuxes the staged
encode into a second staging file with the tag (`-map 0 -map -0:d? -c copy -metadata
creation_time=…`, plus `-movflags +faststart` when the preset has `Optimize: true`), the
engine checks the result and replaces the staged encode with it, all before Finalizing. A source without a tag is published as encoded. A failed remux
fails the job but keeps the encode, and **Retry failed** runs only the remux; the
persisted job step makes this survive Force stop, pause and restart. A scan that
contains videos checks that ffprobe and ffmpeg run. Their paths are under **Advanced**.

**Keep original modified time** (Output organization, off by default) gives each
published image or video the source's modified time. It is set on the staged file just
before the hard-link publication; a failure is a warning, not a job failure. Details,
retry semantics and the divergence from legacy are in
[porting-milestones.md](porting-milestones.md#3-restore-video-creation_time-metadata--done).

## Convert Off (copy-only)

With **Convert** off (Conversion card, on by default, locked with the setup while a
queue exists), the scan plans every file below the source, media or not, as a copy that
keeps its name and extension. System files (`desktop.ini`, `Thumbs.db`, `ehthumbs.db`,
`.DS_Store`) are skipped and the queue says how many. Re-organize and Rename apply as with conversion, and
non-media files share their counters, as in the legacy app. Empty folders are created
too; with Re-organize only empty first-level folders remain. No HandBrake, ffprobe or
ffmpeg is needed or checked. A copy runs on a worker thread in the engine's
converter slot, stages as `<job UUID>.copy`, keeps the source's modified time whatever
**Keep original modified time** says, and is published by the same hard link after
Finalizing. Pause waits for the current copy; Force stop ends it within one 1 MiB
buffer and removes the partial file. The queue shows a COPY badge and copy progress;
the Images and Videos tabs list copies by extension, other files under All files only.
Behavior, the empty-folder rules and the divergences from legacy are in
[porting-milestones.md](porting-milestones.md#5-convert-off-copy-only--done).

## Auto-extract archives

**Auto-extract archives** (Archives card; on for a fresh setup, off for restored sessions
that predate it) extracts the archives directly in the source folder before the queue is
planned: zip, 7z, rar, tar, tar.gz, tar.bz2 and tar.xz, and multi-volume sets
(`x.part1.rar`, `x.7z.001`, …) as one archive. Archives in subfolders, and all archives with
the option off, are ordinary files. 7-Zip does every format; its path is under **Advanced**,
and a scan that finds archives first checks that 7-Zip runs, reads the needed formats and
extracts a tiny test archive.

The scan plans only the archives and starts extracting at once, one archive at a time, into
`<workspace>/extracted/<job UUID>`: the source and the output are not touched. The queue
shows each archive with an ARC badge and Extracting 42% / Extracted / Password required /
Corrupt or unsupported. Pause waits for the current archive, Force stop ends 7-Zip and
removes its partial folder, and a restored queue extracts unfinished archives again. When
all are done, the files of the source plus each extracted folder are planned, each archive's
folder acting as a first-level parent named after the archive (`photos.zip` → `photos/`) for
Re-organize and Rename. The queue then waits in Ready for Start as usual.

A failed archive (no password opens it, damaged, does not fit, contains links, 7-Zip
missing) is a failed item with its reason and never blocks the other archives or files.

**Password vault.** Each archive is tried without a password first (an explicit empty `-p`,
so 7-Zip never waits at a prompt), then with each password of the vault in list order, as
legacy did; only Password required moves on to the next one, and the first success ends
the attempts. The password goes to 7-Zip's stdin, never on its command line, so it is not
in the process list or the logs. When none works the archive fails as "Password required —
none of N vault passwords worked". The vault is the legacy `{"passwords": [...]}` file,
by default `config\archive_passwords.json` beside the app; **Archive password vault (JSON)**
under **Advanced** can point at the Python app's file to share it during the migration.
The **🔑 Archive passwords** section of the Archives card lists the entries masked, adds
(masked input with a show toggle) and removes (with confirmation), also while a queue
exists. Adding a password retries nothing by itself; a password that worked is tried first
for the same archive while the app runs, and is never stored. A vault file that exists but
cannot be read (not JSON, wrong shape) is reported by a notice at the scan, which goes on;
archives that need a password then fail until it is fixed.

**Retry failed** extracts failed archives again, also after Start and after the batch
finished: before any file was attempted it plans the whole queue anew; later the archive's
files alone are planned and appended to the queue in the folder reserved for it at the
scan, so no other file's name or number changes, and they are converted or copied and
published on Resume. An archive folder named like an entry of the source root or like
another archive's folder refuses the scan instead of merging. Arguments, verified 7-Zip
messages, the state model, the password transport, the retry rules, safety checks and
divergences from legacy are in
[porting-milestones.md](porting-milestones.md#6-auto-extract-archives-and-password-vault--done).

## Current scope and remaining migration

Working slice: image/video conversion, Convert Off (copy-only), Auto-extract archives
with the password vault, preview, natural ordering, legacy parent/child Re-organize and
per-parent Rename, queue status grouped by first-level parent, graceful pause/resume, Force stop, retry failed jobs and
restore checkpoint.

Native HandBrake `p`/`r` control via Windows console/ConPTY remains a separate
integration milestone; the GUI deliberately offers only finish-current-file pause.
See `handbrake-native-pause-research.md`. Complete legacy-flow parity is not implemented
yet.

## Checks

```powershell
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
python tests-rust/test_launcher.py
python tests-rust/test_log_query.py
```

The tests that compare plans and output trees with the legacy Python modules, and the
process-lifecycle fixtures (which stand in for external tools with small Python
processes), require `python` on PATH with natsort, Pillow and rich; the app itself does
not. Image conversion is tested in Rust (`src-rust/image_convert.rs`). An opt-in parity
check against Pillow is described in
[image-conversion.md](image-conversion.md#re-checking-parity-with-pillow).
All conversion fixtures use temporary folders; no real input/output collection is
used. HandBrake runtime tests are separate from these checks. They need HandBrakeCLI,
ffprobe and ffmpeg on PATH and cover encode progress and `creation_time` restoration:

```powershell
cargo test -- --ignored real_handbrake
```

Archive tests with the real 7-Zip (and, when `C:\Program Files\WinRAR\Rar.exe` exists, RAR
fixtures it creates) are opt-in too, including the vault passwords, Retry failed after the
batch finished and a scan of every written file for the fixture passwords; the default
suite uses a fake 7-Zip and Python's `zipfile`/`tarfile` for the comparison with the
legacy modules. Tests use temporary vault files only:

```powershell
cargo test --test pipeline -- --ignored real_7zip
```
