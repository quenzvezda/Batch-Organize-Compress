# Architecture and recovery

The desktop interface uses egui/eframe. A dedicated Rust engine thread owns the
session, job states and converter processes. The GUI sends commands and displays
snapshots from the engine.

See the [README](../README.md) for installation, first launch and the batch
workflow. [Development checks](#checks) and [installer packaging](installer.md)
cover source builds. Use **Open logs** in the GUI and the
[diagnostics guide](debugging.md) to inspect an unexpected result.

## Batch entry points

**Scan input** inventories the Input tree. It can run before Output is selected.
The Input inventory shows the scan as a folder tree: the first-level folders, then the
archives (with their ARC badge) and the other files of Input itself. A folder row shows what
lies below it, *102 images · 0 videos · 842.3 MB* (archive and other files when there are
some), and opens on a click to its subfolders and files, indented in the same row style; a
file row shows its size. The scan records each entry's kind and size
(`input::Inventory::kinds` and `sizes`, read with the directory listing), the GUI builds the
tree once per scan, folders start closed, and only the rows in view are drawn, so an Input
of many thousands of files scrolls as smoothly as a short one. An archive set's row (its
first volume) has a chevron too: opening it lists what the archive holds, without
extracting anything, and **List all archives** on the amber banner lists every set in turn
(see [Listing archive contents](#listing-archive-contents)). Scanning never lists an archive
by itself.
**Extract archives** is a separate, resumable session that extracts files into
Input and moves successfully handled volumes to Archived originals. **Start batch**
validates the conversion or copy plan and starts the queue.

Input and Output must be separate, absolute, accessible, non-overlapping
directories. Before starting a batch the app asks before creating a missing Output
or using a non-empty Output. It checks the reviewed paths again before preparation.
Conflicting output paths fail the plan, and publication preserves existing files.

**Files that are not media.** With Convert on, a batch plans images and videos only. The
Input inventory lists the other files (archive volumes and system files aside) with their
types, *7 files are not image or video — left out of the batch (pdf ×5, ts ×1, txt ×1)*,
and **Move to Archived originals** moves them there after a confirmation, each to the same
relative path (`Input/A/notes.txt` → `Archived originals/A/notes.txt`), then
scans Input again. Nothing is replaced: a file whose target exists stays in Input and the
notice names it. On one volume a move is a rename; across volumes the file is copied,
flushed and compared before the source is deleted (`input::move_other`), so an
interruption leaves each file in one place or the other. The files a plan leaves out are
also logged and announced when the batch is planned (`Session::skipped`), whether or not
they were moved.

**The move runs on a thread of the engine's** (`mover::Mover`), so a large move across
drives blocks neither other commands nor snapshots. The same mover, with its progress and
Stop, moves items dropped on the window into Input (`mover::Purpose` tells the two apart;
see [Dropping files and folders](#dropping-files-and-folders-on-the-window)).
`Command::ArchiveOthers` is accepted with no job in flight, no other move, and no session
or one that is Ready, Finished or Stopped; it scans Input, builds the moves (`input::others_to_archive`, which checks Archived
originals with `paths::inspect_archived_originals` before anything moves), starts the
thread and returns. The thread reads the sizes, then moves one file after the
other. Every engine tick (at most 50 ms apart, and at once when the thread ends and wakes the
loop) sends `Event::MoveProgress` with the files handled of the total, their bytes plus what
is copied of the current file, and that file's path, but only when something changed. When
the thread has ended the engine logs `non_media_archived`, sends `Event::MoveFinished`
(`moved`, `kept`, `stopped`), the notice, and the new scan of Input.

While files move, the engine refuses Scan input, planning (Start batch and the answers to
its questions), Extract archives, Restore queue, Resume, Retry failed (of the queue or of
one folder), a second move and a drop's inspection or move into Input with *Wait until the
files have been moved to Archived originals.*; settings and Stop are accepted. **Stop**
(`Command::StopMove`) moves no further file: the file in progress is finished (a rename, or
the copy that is verified before its source is deleted), and every file not attempted stays
in Input, reported as kept with the reason `Stopped` (the notice starts *Stopped after moving
12 files to Archived originals.*). Closing the window stops the move the same way and waits
for that file.

The GUI shows the move as a card at the top of the workspace (above the inventory, the
queue overview or the empty state), laid out like a queue row: a MOVE badge, the title
(*Moving files to Archived originals*) and *3/120 files · 1.2 GB of 4.8 GB · notes.txt*
(the file's path on hover), **Stop** on the right, and a bar across the card by bytes (by
files while no bytes are counted). The banner that started the move is hidden meanwhile.
The status line says the same with a spinner; scanning, starting and the setup wait until
`MoveFinished`. The result is the usual notice above the status line.

**After planning.** Once a plan exists the queue replaces the Input inventory, so its
overview (not inside a group) shows the same banner and **Move to Archived originals** for
the files the plan left out, while the queue is Ready, Finished or Stopped, nothing runs,
Convert is on and some are left. That list is `Session::skipped` minus the files of an
archive extracted into the batch's workspace, which are not in Input
(`Session::skipped_in_input`). The GUI sends `ArchiveOthers` with `from_queue`, and the engine
moves exactly that list from the session's Input (Output is checked too, so Archived
originals cannot lie inside it) instead of scanning: a file added to Input since the plan
is not the queue's and stays. The skipped files are no jobs, so a Ready plan stays as it is
and can start afterwards. When the move ends the moved files leave `Session::skipped`, the
checkpoint is written and a snapshot sent; the notice follows, without a new scan of Input,
so the queue stays on screen. The inventory's own banner still sends a scan-based move, also
while a finished queue is loaded, because that inventory may be of another Input.

**Media by extension, `.ts` by content.** A file is an image or a video by its extension
(`model::media_kind`), with one exception: `.ts` is also the extension of TypeScript source,
so a `.ts` file is a video only when its first bytes are an MPEG transport stream (the sync
byte 0x47 at offsets 0 and 188, or 4 and 192; `metadata::is_mpeg_ts`). Any other `.ts`
file, or one that cannot be read, is not media: the inventory lists it with the other files
and a converting plan leaves it out (`Session::skipped`) instead of failing it as a
HandBrake job. The scan and the planner share this check (`model::detected_media_kind`), so
the inventory counts what the batch plans. `m2ts` and `mts` name nothing else and stay
extension-only. Convert Off copies every `.ts` file without reading it.

Images become JPEG, or lossless WebP when their transparency is used (see
[image-conversion.md](image-conversion.md#transparency-and-the-webp-output)), and videos
become MP4. HEIC and HEIF count as images only in builds with the experimental `heic`
feature ([heic.md](heic.md)); otherwise they are files that are not media. The video
encoder uses the first named preset in the selected HandBrake JSON. With Convert off, the
app copies files in their original formats. See [Convert Off](#convert-off-copy-only).

## Data locations

`runtime::discover` resolves the locations once at startup and logs them as
`app_locations`. *App folder* is the executable's folder, or the checkout for `cargo run`
(`target\debug`/`target\release` below a `Cargo.toml`). A *development checkout* is an app
folder with a `Cargo.toml`, which includes `Batch Mover.exe` built into the checkout. The
*data folder* is `%LOCALAPPDATA%\BatchMover` (else `$XDG_DATA_HOME/BatchMover`); without
either variable the app does not start, rather than writing beside itself.

| What | Installed copy | Development checkout | Access |
| --- | --- | --- | --- |
| `settings.json` (and `settings.json.bad` copies) | data folder | data folder | read/write |
| Checkpoint `rust-session.json`, its `rust-session.lock`, `pending-shutdown.json` | data folder | data folder (an older `sessions\rust-session.json` is copied there once) | read/write |
| Diagnostic logs `logs\*.jsonl` | `logs` beside the checkpoint: data folder | data folder | write |
| Default password vault `archive_passwords.json` | data folder (an older `config\archive_passwords.json` beside the app is copied there once) | same | read/write |
| A vault chosen under Advanced | where the user chose it | same | read/write |
| Bundled video presets `config\*.json` | app folder; **Video preset** Browse starts there | checkout `config` | read only |
| Fallback preset `default-video-preset.json` (embedded copy, only when `config\NVENC 1080p30 35Q.json` is missing) | data folder | data folder | written once |
| Vault template | embedded (`config\archive_passwords.example.json` at build time) | same | — |
| Completion sound | embedded (`assets/audio/complete.wav` at build time) | same | — |
| Bundled `bin\7z.exe` with `bin\7z.dll` (the installer ships them; before Program Files and PATH) | app folder | checkout `bin` | read/run |
| HandBrakeCLI downloaded by setup: `tools\HandBrakeCLI\<version>\HandBrakeCLI.exe` and its `doc\` (GPL `COPYING`, `LICENSE`, …) | data folder | data folder | written once per version, then read/run |
| Partial download `tools\downloads\<asset>.part`, install staging `tools\HandBrakeCLI\.staging-<id>` | data folder | data folder | write, removed after the install (a `.part` stays after a cancelled or failed download, to resume) |
| Default source and destination (no remembered folder) | empty: the user chooses | `input` and `output` in the checkout | — |
| Output files and empty folders | the destination folder | same | write |
| Batch workspace `.batch-mover-temp\<batch>` | beside Output for processing, beside Input for standalone extraction | same | write, removed after success |
| 7-Zip check archive | a temporary folder in the system temp folder | same | write, removed |

Writes are atomic where a file is replaced (settings, checkpoint, vault: a flushed
temporary file in the same folder, then renamed). A relative vault path is refused, because
it would be written into the working folder, which can be the app folder.

**One-time copies at startup.** Both keep the original, log the paths only, and show a notice
in the action bar once (the copy exists afterwards):

- *Vault.* When `settings.json` names no vault (`setup.vault` is `null`, the default), the
  data folder has no `archive_passwords.json` yet, and the former default
  `config\archive_passwords.json` beside the app exists, its bytes are copied to the data
  folder (`vault::migrate`; a temporary file that never replaces an existing vault). A
   vault chosen in the settings stays in use. `null` selects the default in the data folder.
  folder. When the copy fails, the notice says so, the former file stays the default for
  that launch (its passwords are still tried) and the copy is tried again at the next start.
  A queue restored from a checkpoint that recorded the former default uses the copy instead
  (`restored_vault_mapped`), so a password added while it is shown lands where new scans
  read it.
- *Checkpoint.* Earlier builds used `sessions\rust-session.json` of a development checkout
  while one existed. That special case is gone; one existing there is copied to the data
  folder once when the data folder has none, and the data folder's checkpoint is used from
  then on. When that copy fails, the old checkpoint (with its lock and logs beside it) is
  used for that launch. A `pending-shutdown.json` and logs under `sessions` are not copied.

## Remembered settings

`settings.json` in the application data folder holds the sidebar choices as defaults for
the next scan (`src/settings.rs`). The folder is the one `runtime::discover` uses for
every file it writes: `%LOCALAPPDATA%\BatchMover` (else `XDG_DATA_HOME`; see
[Data locations](#data-locations)). The file lands there for an installed copy, for
`Batch Mover.exe` in the checkout and for `cargo run` alike. A development build and an
installed copy of the same Windows user therefore share one settings file, one checkpoint
and one default vault; the checkpoint lock keeps two copies from owning the queue at once.

**Fields** (`version` 1):

| Key | Remembered |
| --- | --- |
| `setup.input`, `setup.output` | Last Input and Output paths. The defaults are `input` and `output` in a development checkout and empty fields in an installed copy. |
| `setup.archived_originals`, `setup.start_after_extract` | Archived originals override and whether to start the batch after extraction. Without an override the archive folder is a sibling of Input. |
| `setup.convert`, `quality`, `resolution`, `reorganize`, `rename`, `keep_modified_time` | Values shown in the sidebar. Earlier settings may also have `auto_extract`, which applied to the prior workflow. |
| `setup.sound` | `enabled` and `repeats` of the completion sound. |
| `setup.shutdown_delay_minutes` | Only the delay. The **Shut down when finished** checkbox is never stored and always starts off, so a later batch cannot power the PC off by surprise. |
| `setup.parallel` | `"Auto"` or `{"Fixed": n}`. |
| `setup.preset`, `setup.vault`, `setup.tools.{handbrake,sevenzip}` | Only a path the user chose instead of the default or the discovered tool; `null` means discovery and the defaults still apply (a newly installed tool, the vault in the data folder). `ffprobe` and `ffmpeg` overrides of earlier builds are ignored and dropped at the next save. |
| `ui.keep_awake` | **Keep the PC awake while a batch runs** (Settings → General), on by default. |
| `window` | `x`, `y`: outer top-left corner in physical pixels; `width`, `height`: inner size in points; `maximized`. |
| `tools_setup` | `"done"` (setup was closed with both tools working) or `"skipped"` (closed with one missing or broken). Absent until setup was closed once, so it opens at the next start; settings files of earlier builds have no such key and show it once. An unknown value counts as absent and does not make the file corrupt. (Not `setup`: that key holds the sidebar choices.) |
| `sections` | Which collapsible sections are open: `completion_sound`, `shutdown`, `parallel_images`, `archive_passwords`, `advanced`. |

Values are clamped to the sidebar's ranges on load. Unknown fields are ignored and missing
ones take their defaults, so older and newer files load; a file with another `version`
is read the same way and written back as version 1.

**Tool overrides.** The sidebar field is compared with what discovery found (both without
the `\\?\` prefix, and without case on Windows); only a difference is stored. A tool that setup
downloads or that discovery finds is therefore never stored; one chosen with **Locate…** is,
unless discovery would find the same file. An override whose file no longer exists
(a bare program name such as `7z` counts as existing: it is looked up on PATH) is replaced
by the discovered path in the sidebar, and a notice names it. It stays in `settings.json`
until the user changes that field or scans with the default, so a disconnected drive does
not lose it. The vault is not checked: it is created when the first password is added.

**Precedence with sessions.** A restored queue keeps its own session settings, and the
sidebar shows them while the queue exists, as before. `settings.json` only seeds new scans:
values that merely appear in the sidebar because a queue was restored or scanned are not
remembered. The GUI reports the sidebar every frame and only fields that changed since the
previous frame are taken over (`settings::Remembered::observe`), so changing Parallel
images or the shutdown delay while a restored queue runs remembers that one value, not the
queue's folders. After **Edit setup** the sidebar keeps the queue's settings: the user is
about to adjust and rescan that queue, and silently swapping folders and options back would
make the next scan differ from what the sidebar showed. Each value becomes remembered when
the user changes it. **Extract archives** and **Start batch** save the current sidebar
settings. Window size, position and open sections are remembered whenever they change,
with or without a queue.

**Saving.** The first change after a save is written one second later together with every
change made meanwhile, so the file is written at most once a second (for example while
dragging a slider or the window edge); a change undone within that second is not written.
Closing the window writes what is pending, before the engine stops so the save is logged.
Each write is atomic: a flushed temporary file beside it replaces `settings.json`.

**Corrupt files.** A file that is not valid JSON, not UTF-8, has a value of the wrong type
or cannot be read is renamed to `settings.json.bad` (when that exists already, to
`settings.json.<yyyyMMdd-HHmmss>.bad`, so an earlier copy is kept), the defaults load, and a
notice in the action bar names the problem and where the old file went. When it cannot be
renamed, nothing is saved during that launch, so the unreadable file is not overwritten.

**Window geometry.** `settings.json` is the only source of truth (eframe's own persistence
is not enabled). The window opens with the remembered size; on the first frame the
remembered position is used only when at least 100×16 pixels of the title bar would lie on
a monitor's work area (`settings::restorable_position`, monitors listed with
`EnumDisplayMonitors`). Otherwise, for example after the monitor it was on was removed,
Windows places the window. A maximized window is maximized again on the monitor of its
remembered position; while maximized or minimized the normal geometry is kept. With
monitors of different scaling the size can be off by their ratio for the first frame
until Windows rescales the window.

## Conversion tools and first-run setup

HandBrakeCLI encodes video; 7-Zip extracts archives. `src/tools.rs` handles discovery
and status, `src/download.rs` installs the pinned HandBrakeCLI, and
`src/ui/setup.rs` presents first-run setup.

**Discovery order** (`tools::candidates`; the first file that exists wins, nothing is run to
pick it, and the result seeds the sidebar fields at startup):

| Tool | Order |
| --- | --- |
| HandBrakeCLI | 1. a path the user chose (`setup.tools.handbrake`); 2. app-managed, the pinned version: `<data>\tools\HandBrakeCLI\<pinned>\HandBrakeCLI.exe`; 3. app-managed, other downloaded versions, newest first (after the pin was bumped); 4. system: `HandBrakeCLI\` or `HandBrake\` under `%ProgramFiles%`, `%ProgramW6432%`, `%ProgramFiles(x86)%` and `%LOCALAPPDATA%\Programs`; 5. PATH (process PATH, then the user and machine `Path` from the registry). |
| 7-Zip | 1. a path the user chose (`setup.tools.sevenzip`); 2. bundled: `<app>\bin\7z.exe`; 3. system: `7-Zip\` under the Program Files folders, `%LOCALAPPDATA%\Programs\7-Zip`, `%LOCALAPPDATA%\7-Zip`; 4. PATH. |

Without a match the field holds the bare program name (`HandBrakeCLI`, `7z`), which the
checks report as missing. The app-managed copy comes before a system install on purpose: the
user downloaded it through the app, and its version is the one the tests pinned. A system
install is never changed or removed.

**Status** (`tools::Status`, shown per tool in setup and logged as `tool_status`): *Found*
(the tool ran and reported a version: `HandBrakeCLI --version` prints `HandBrake 1.11.2`,
`7z i` prints `7-Zip 26.06 …`; with the path and where it came from: chosen by you,
downloaded by Batch Mover, bundled, installed on this PC, on PATH), *Missing* (nothing at any
location) or *Broken* (a file is there but does not run as that tool, or the chosen file is
gone). The checks run without a console window, at most 30 s each, on a thread; HandBrakeCLI
takes about a second because it probes the GPU encoders first.

**Setup window.** It opens at start while `settings.json` has no `tools_setup`, from
**Advanced · conversion tools → Set up tools…** (also while a queue exists) and from the action
bar's **Set up tools** when the queue has files that failed as "not set up". One row per tool
with its status badge (Ready, Not found, Not working, Skipped, Downloading), version, source
and path, and what the tool is for; the header says images work without either.
HandBrakeCLI that does not work offers **Download v1.11.2 (25.7 MB)**, **Locate…** and
**Skip** (a scan with videos asks again); one that works offers **Locate…** to use another
file. 7-Zip offers **Locate…** when missing (the installer brings it). **Continue** (also
Escape or a click outside, once the checks are done) closes the window and stores
`tools_setup`: `done` when both tools work, else `skipped`. A download keeps running after
Continue; its result appears as a notice. Locate… and a finished download put the path into
the Advanced field (an override only when it differs from discovery) and send
`Command::SetTools` to a loaded queue, so Retry failed uses it.

**Download** (HandBrakeCLI only, `download::install` on its own thread):

1. HTTPS GET of the pinned asset with ureq (rustls with the ring provider and the
   webpki root store; no OpenSSL). The proxy from `HTTPS_PROXY`/`ALL_PROXY` applies; the
   Windows system proxy (WinINET settings) is not read. Plain HTTP is refused except to
   loopback (the tests' server), and redirects may not leave HTTPS. Connect timeout 20 s,
   30 s per read; Cancel is checked between reads.
2. The body streams to `<data>\tools\downloads\<asset>.part` with progress (bytes, total,
   speed). A dropped connection is retried up to three times with `Range: bytes=<have>-`;
   a server that answers 200 instead restarts the file. A `.part` left by a cancelled or failed
   download (or a closed app) is resumed at the next Download. A body longer than the pinned
   size, or a `Content-Length` that does not add up to it, fails without retrying.
3. SHA-256 of the complete file against the pinned value, before the zip is opened. On a
   mismatch the file is deleted, nothing is extracted or run, and the row says the file was
   not the expected release.
4. The zip is read with the `zip` crate (pure-Rust inflate). All entry names are checked first:
   an absolute path, a drive, a `..` component or a link refuses the whole archive. Only
   `HandBrakeCLI.exe` and `doc\*` are written, into `tools\HandBrakeCLI\.staging-<id>`.
5. The staged `HandBrakeCLI.exe --version` must report the pinned version (the first time
   downloaded code runs, after the hash matched). The staging folder is then renamed to
   `tools\HandBrakeCLI\<version>`; an existing folder of that version is renamed aside first
   and restored when the rename fails, so the target is always the old or the complete new
   folder. The zip is deleted. Leftover staging folders of a crash are removed at the next
   install.

**Pinned release.** HandBrakeCLI 1.11.2 (`tools::HANDBRAKE`): `HandBrakeCLI-1.11.2-win-x86_64.zip`,
25,721,458 bytes, SHA-256 `80bfe8d5f5d11cc3ef76b834add3ed4e82dee6523ffeb435c283f88b1a21f09d`;
an ARM64 build of the app pins `HandBrakeCLI-1.11.2-win-aarch64.zip` (19,316,730 bytes,
`708ac040bf1ca41d46dbe5f355b588863d60366a67072a974e6829c314ac060d`). How to bump it:
see [Releasing](installer.md#releasing).

**When the app checks tools.** The Input scan reads the directory tree. **Extract
archives** checks 7-Zip, the required archive formats, and extraction of a small
fixture. If 7-Zip is missing or broken, use **Set up tools** to locate a working
copy and retry. **Start batch** checks HandBrakeCLI when Convert is enabled and the
plan includes videos. The tool dialog can download or locate HandBrakeCLI, continue
with the videos marked Failed, or cancel. A successful HandBrakeCLI check is cached
until the executable's size or modified time changes.

**Retry after setup.** The app updates tool paths in the active queue when they
change. After installing a tool or choosing a different executable, use **Retry
failed** to rerun the affected jobs.

**Sidebar scrolling.** The setup column and the queue lists scroll with the wheel and the
scroll bar only (`MOUSE_SCROLL` in `ui.rs`). egui's drag-to-scroll, meant for touch
screens, started a drag on the scroll area behind every press on a widget that does not
drag itself (a ComboBox, a section header, a list row): the press frame scrolled the
column by the pointer movement batched into that frame, moving the mouse while pressed
dragged it, and the release flung it with the pointer's speed. Opening **Parallel images**
after moving down to it therefore threw the column up towards the top, away from the open
dropdown.

## Ownership and recovery

- Rust discovers and naturally sorts inputs, plans output paths, detects filename
  collisions, and preserves first-level parent albums when Re-organize is enabled.
  Child folders are flattened inside each album. Rename numbers direct album files
  from 1 per parent; root files and nested files without Re-organize keep their names.
  Natural ordering follows the former application's default sort. Integration tests
  check all eight combinations of Convert, Re-organize and Rename against recorded
  output trees. Processing reads the source files and publishes results to Output.
- Images are converted in the app by `image_convert::convert` on worker threads, like
  copies: decode, Pillow-compatible RGB conversion and `thumbnail` resize, JPEG with the
  source's EXIF (lossless WebP with alpha for an image whose transparency is used; the
  engine then publishes it as `.webp` instead of the planned `.jpg`), written only to the
  supplied staging file and flushed. Several images or
  copies run at once (see [Parallel image and copy jobs](#parallel-image-and-copy-jobs)).
  Details and the measured parity with the former Pillow worker are in
  [image-conversion.md](image-conversion.md).
- Rust invokes HandBrakeCLI directly with the supplied input, staging path and
  named preset. Separate threads continuously drain its stdout and stderr into a
  bounded diagnostic buffer so a full pipe does not block encoding.
- **Pause** enters Pausing, finishes every job in flight (a video including its date
  restore, which takes milliseconds), writes the checkpoint, then enters Paused. No new job is scheduled in that
  state. Nothing is lost.
- **Force stop** (engine command `StopAndRequeue`, logged as `stop_requeue`) asks for
  confirmation, then stops every job in flight: it terminates/reaps a process, and asks all
  image and copy workers to stop at once (each ends after its current step or buffer),
  removes their partial staging files and requeues the jobs; the batch becomes Paused.
  Normal window close performs the same cleanup and saves.
- Windows converters are assigned to a kill-on-close Job Object. This closes the
  process group if the owning host exits. There is still a short spawn-to-assignment
  window; this first version does not claim atomic process creation/assignment.
- The checkpoint is `%LOCALAPPDATA%\BatchMover\rust-session.json`, separate from
  legacy Python sessions, for development checkouts too (an older checkout
  `sessions/rust-session.json` is copied there once, see [Data locations](#data-locations)).
  Each write flushes a temporary file and replaces the
  checkpoint; during steady progress it is written at most once a second, state changes at
  once (see [Checkpoints](#checkpoints)). Interrupted jobs restart from their beginning.
  Completed jobs remain completed.
- New sessions (schema 2) stage conversions and copies in a sibling workspace:
  `<output parent>/.batch-mover-temp/<session UUID>/converted`. Standalone extraction
  stages jobs beside Input before publishing to their source folder and archiving
  their volumes. Cleanup checks the workspace ownership marker first.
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
- Source size/modification time is checked before a job converts: for an image on its
  worker thread, right before the conversion; for other jobs on the engine thread before
  they start. This is a lightweight change check, not a content hash or a lock against
  external modification.
- Several image or copy jobs run at once, each on its own worker thread; a video or an
  archive always runs alone (see
  [Parallel image and copy jobs](#parallel-image-and-copy-jobs)).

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
first-level source folder and **Root files** for files directly in Input. A standalone
extraction queue shows one row per archive, with an ARC badge, its extraction progress
or an error such as **Password required**. During processing, the extracted folders are
grouped like the other input folders. Rows use the plan's natural order, with Root files
last, and keep their place while the batch runs. Each row has its badge
(DIR, ARC, ROOT), the name, where its files go, a small progress bar, `done/total`
(converted or published files), a status chip (Pending, Extracting N%, Extracted,
Converting, Copying, Paused, Converted/Copied while finalization still has to publish
them, Done, Needs attention, or the archive's failure) and the failed count. Every row that
holds a running file is highlighted, with a spinner beside its chip; the open group's
header and each running file's row in a group show the spinner too, and so does the line
above the tabs: "Now converting …" for one file, or **Converting 8 files · auto (limit 8)
· photo 0042.jpg** while several images run, naming the file that started last (its
tooltip lists them all).

The active rows do not blink between two files. The engine reports a finished file in
the same snapshot as the start of the next one (it starts the next jobs before it
publishes, so the GUI never receives a running batch with nothing running). The GUI also
holds the activity across any snapshot that still has such a gap (a file that fails to
start, one already published before a crash, a moment without a free slot;
`groups::Activity`): the file that ran last stays named until the next one starts, and
its group stays highlighted with its Converting/Copying chip while it has pending files,
until a file of another group starts. All of it ends when the batch pauses, finishes or
stops, or nothing is left to run. The spinners turn
only while the batch runs or is pausing, at about 30 frames a second and only while
visible; paused, finished or idle, the window repaints at its usual 100 ms. Status chips
and counts sit in fixed columns (counts right-aligned, a reserved spinner slot), so rows
keep their height and nothing moves when a status or count changes.

Clicking a row opens that group: a breadcrumb `‹ All folders / <name>` (Esc and the mouse
back button go back too), the group's status, a summary such as `118/240 · 2 failed`, and
an output preview, `→ Album A 1..100.jpg` with Rename (with the extensions when they
differ, and how many files in subfolders keep their names), otherwise the destination
folder. The preview shows the planned names, so an image whose transparency is used is
counted under `.jpg` there although it is published as `.webp` under the same name. Below
it are the group's file rows and File details as before; an archive group lists the archive
itself first, so its error and attempts stay one click away.

The Images, Videos and Failed tabs keep their global counts. In the overview they choose
the groups shown and what each row counts (Failed lists only groups with failures, with
their failed count); in a group they filter its files. **Show current**, beside "Now
converting …", opens the group of the file that started last, selects the file and
scrolls to it, and switches to All files when the current tab hides it.

The groups are built once per engine snapshot (`groups::Overview`, linear in the number of
jobs), not per frame; progress events only move the active rows. While images run in
parallel the engine sends a snapshot at most every 100 ms (each finished or started file
alone would be dozens a second); state changes are sent at once. Both lists draw only the
visible rows (`ScrollArea::show_rows`), so queues with thousands of files scroll smoothly.
The open group is remembered by name across snapshots and closes when it disappears (Edit
setup, a new scan).

The open group's header has two actions beside its status. **↻ Retry failed** appears when
the group has failures and is enabled under the same conditions as the action bar's (the
batch is Paused, Finished or Ready, no command is waiting for its answer and no files are
being moved). It sends `Command::RetryFailedJobs` with the IDs of the group's failed jobs,
its archive included, and only those are queued again; failures in other groups stay failed.
A retry of some jobs never plans the queue anew, even before the first file was attempted,
since that would reset the other groups too: a failed archive is extracted again and appends
its own files (`append_archive`), as after Start. During an extraction pass, or in a
standalone extraction queue, which has no files to append to, the retried archive rejoins
the extraction pass instead. IDs that are not failed are ignored, and an ID that is no
longer in the queue refuses the whole command. **🗁** opens the folder the group's files go
to (`Group::output_folder`): its folder directly below Output, Output itself for Root files,
or the target folder in Input of a standalone extraction; it is disabled while that folder
does not exist. Both commands log `retry_failed` in `command_received`, with `scope` `all`
or `jobs` and, for a group, the number of `jobs`.

## Dropping files and folders on the window

Dragging files or folders from Explorer over the window shows an overlay. The whole window
is the drop target because winit 0.30, which eframe 0.33 uses, ignores the cursor position
of its Windows `IDropTarget` callbacks (`DragEnter`, `DragOver` and `Drop` take `_pt`), so
a drop cannot be matched to the field under the cursor. A chooser asks what the drop is for:

- **One folder:** *Use this folder as*, with the folder's name and the folder it sits in,
  and Cancel · Output · Move into Input · **Input**. Output and Input fill that field, only
  while the setup is editable, as for the fields themselves.
- **Files, or several items:** *Move 3 items into Input?*, with a list of them (an icon by
  kind, the name, the folder it sits in and a file's size; about six rows in view), and
  Cancel · **Move into Input**. Without an Input folder the drop only gives a notice.

The chooser and the confirmation below share one width and button row: Cancel leftmost, the
main action rightmost, all buttons the same height. Esc or a click outside cancels.

**Move into Input** moves (never copies) the dropped items into Input under their own names:
a loose file lands in Input itself, a folder keeps its structure below Input. It needs no
open queue (none, or one that finished or was stopped, nothing in flight, no command
waiting), no other move, and an Input field that names an existing folder; otherwise the
chooser shows why and the button stays disabled. The engine refuses the commands under the
same conditions (*Close the current queue before moving files into Input.*), so a queue's
source never changes under it.

1. `Command::InspectDrop` counts the items on a thread of its own (a folder may hold tens of
   thousands of files) and answers `Event::DropInspected`: files, bytes and folders that
   would move, whether an item is on another drive or share than Input (the first component
   of the canonical paths, `\\?\C:` or `\\?\UNC\server\share`), and the items skipped
   whole. An item is rejected when it no longer exists, is a link or junction (not
   followed: it could move files that live elsewhere), is Input itself, lies inside Input,
   or contains Input (a folder cannot move into itself). An item collides when Input
   already has its name, or an item dropped before it took that name (compared without
   case); it is skipped, never merged or replaced, as `Move to Archived originals` skips a
   file whose target exists.
2. The confirmation asks *Move 120 files in 4 folders into Input?* with the size and the
   Input folder, says that the items are moved, not copied, that this cannot be undone and
   that nothing in Input is replaced, and for another drive adds an *Other drive* note:
   each file is copied, checked and deleted at its source, which takes a while for large
   videos. The skipped items are listed under a collapsed *2 items will be skipped*, the
   first five with their reason. The confirmation is the only safeguard: there is no undo.
3. `Command::MoveIntoInput` carries the `request_id` of that inspection; another or older
   one is refused (*This drop is no longer current.*). The engine logs `drop_move_started`
   (items, files, bytes, folders, `cross_volume`) and starts the mover's thread
   (`mover::Mover::start_into_input`), which checks every item again before it moves it.
   A folder on Input's volume moves whole by one rename, which is instant whatever it
   holds. On another volume, or when the rename reports one (`ERROR_NOT_SAME_DEVICE`, a
   volume mounted in a folder), its files move one by one with the verified copy of
   `input::move_other`; each folder that is empty afterwards is made in Input and removed
   at its source, deepest first. A file whose target exists, a link, or a file that fails
   stays where it is with the folders that hold it, and the notice names such a folder as
   moved only in part.

Progress, Stop and closing work as for [the move to Archived originals](#batch-entry-points):
`Event::MoveProgress` (with `into_input`) drives the same card, titled *Moving files into
Input*, with the full path of the file being moved on hover; **Stop** lets the file in progress (or
the folder being renamed) finish and leaves the rest where it is, a folder moved file by
file then partly in Input and partly at its source. Meanwhile other commands that read
Input are refused with *Wait until the files have been moved into Input.* When the thread
ends the engine logs `drop_move_finished` (`moved`, `kept` with reasons, `left` for the
folders moved in part, `stopped`; path lists cut at 50), sends `MoveFinished`, the notice
(*Moved 120 files into Input.*, then how many items stayed where they were with the first
reason) and a new scan of Input (`Event::InputScanned` without the archive prompt).

## Batch controls

The action bar shows only the buttons that apply to the current state. Each has a
tooltip, also while it is disabled.

| State | Buttons (left to right) |
| --- | --- |
| No queue | Restore queue (if available), **Scan input** |
| Input inventory | **Extract archives** when archives are present, or **Start batch** when Output is set |
| Ready | Edit setup and the action for the current queue, including **Retry failed** after a failed extraction |
| Running | ⏹ Force stop, **⏸ Pause** |
| Finalizing | **⏸ Pause** |
| Pausing | ⏹ Force stop, disabled **⏸ Pausing…** |
| Paused | 🗁 (Open output folder), ↻ Retry failed (when jobs failed), ✏ Edit setup, **▶ Resume** |
| Finished | Open Output, Retry failed when applicable, **Scan input** |

**Pause** finishes the files in progress, then pauses; nothing is lost. No file starts once the engine has applied it. For a video this
can take minutes, so while pausing the status line says what it waits for and what Force
stop would cost: *Pausing · waiting for ORGE_女巫 (4).mp4 to finish (42%)* with *Force stop
discards it; it restarts from the beginning when you resume.* below; *Pausing · finishing 8
files* while several run; *… to finish extracting (42%)* for an archive. The recording
date is restored within the engine tick that collects the encode, so the status never waits
for it (the *… restoring its recording date* texts remain for a snapshot that would catch
it). A long
name is cut to one line (the full text is in its tooltip), and the button keeps the same
width in every state, so the bar does not move.

**Feedback and repeated clicks.** A click shows its result at once: Pause switches the bar
to Pausing before the engine has answered. Every command the GUI sends is counted, and the
engine answers each one with `Event::Handled` (the number handled so far) after its
snapshot or error; until then the buttons that send a command stay disabled and a spinner
turns, so a second click cannot queue the same command again. Before, any snapshot of
steady progress counted as the answer, so a Pause still queued in the engine showed an
enabled Pause button again. **Force stop** discards the files in progress now. It first asks
in an in-app window that names the file and its progress, e.g. *Force stop ORGE_女巫
(4).mp4 at 42%?*, with **Force stop** and **Keep converting**; with several files it asks
*Force stop 8 files?* and names up to three (*IMG_0045.jpg, IMG_0046.jpg, IMG_0047.jpg and
5 more*). Escape or a click outside keeps converting. If a single named file finishes
before the answer, nothing is stopped and a notice says so. Several images end and start
all the time, so that window lists the files running at each moment and stops those; it
closes with the notice only once none runs. The icons come from egui's bundled emoji/icon fonts, so no extra
system font is needed.

## Parallel image and copy jobs

Image and copy jobs run side by side; a video (HandBrake, then the restore of its date) and
an archive extraction always run alone. The engine dispatches in plan order: it starts the first
pending job, then the next, while the job is an image or a copy, fewer than the limit run,
and its memory estimate fits. A pending video or archive waits until every job in flight
has finished (drain), then runs with nothing beside it, and no image starts while it runs.
Output names come from the plan, so the order in which files finish changes no name or
number. A job's worker thread runs at below-normal CPU priority (`SetThreadPriority`, not
background mode, which would also lower its disk priority), so programs at normal priority
get the processors first.

**Setting.** *Parallel images*, a section of its own in the setup sidebar: **Auto
(adaptive)**, the default, or a fixed number from 1 to the logical processors (1 is the
sequential behaviour of earlier versions). It is part of the batch's `Config` (`parallel`,
`"Auto"` or `{"Fixed": n}`); sessions written before it load as Auto. A global
`settings.json` is a separate, later task.

Like *Shut down when finished*, it stays editable while a queue exists, also while it runs.
The section title shows the setting and, while the batch runs in Auto, the limit in effect,
e.g. *Parallel images · Auto · now 8*. A change sends `Command::SetParallel`, applied in any
state: it is checkpointed at once and logged (`parallel_setting_changed`); a lower limit
stops no running job, dispatch just starts no new one until fewer run; during a run the new
limit is sent and logged (`parallel_limit_changed`, reason `setting`): a fixed number as it
is, Auto from the latest load sample. Without a queue the setting goes with the next scan.

**Adaptive limit** (`src/parallel.rs`, pure logic with an injectable sampler). Every
second the engine samples system CPU (`GetSystemTimes`), this process's CPU
(`GetProcessTimes`) and free physical memory (`GlobalMemoryStatusEx`). The load of *other*
programs is `system − own`, in processors: `other`. With `cores` logical processors and
`max = min(cores − 1, 16)`:

- a run (Start, Resume, Retry) starts at `round(cores − other)`, from the load since the
  previous sample (taken also while the queue waited), clamped to `1..=max`;
- the limit drops at once to `round(cores − other)` when it is above that;
- it rises by one per interval while `limit + 1 ≤ cores − other − 0.5`, not for two
  intervals after a decrease (hysteresis: a band of one processor in which it stays);
- free memory below the reserve (a tenth of the total, at least 1 GiB) halves it at once;
  below twice the reserve it does not rise;
- it never goes below 1. A lower limit stops nothing: running jobs finish, and no new one
  starts until fewer run.

**Memory budget.** Before an image starts, `image_convert::probe` reads its dimensions from
the header (on the prober threads, see [Engine loop and command
latency](#engine-loop-and-command-latency)) (a JPEG's frame header, skipping other segments with a seek; PNG, GIF and BMP
from their first bytes) and `memory_estimate` gives `file bytes + width × height ×
(decoded bytes per pixel, at least 4, + 4) + 16 MiB` (a 6000×4000 JPEG of 10 MB: about 209 MiB; its
measured peak is about 195 MB; a lossless JPEG counts 16 bytes per pixel, see
[image-conversion.md](image-conversion.md#speed-and-memory)). A copy counts 2 MiB. A job starts only when the estimates of
the jobs in flight plus its own fit into the free memory minus the reserve; the jobs in
flight are counted in full even when part of their memory is already allocated (and missing
from the free memory), which errs towards fewer jobs. With nothing in flight one job always
starts.

**Wake-up.** An image or copy worker sets its done flag and wakes the engine loop
(`Command::Wake`, internal) when it ends, so the engine collects it and starts the next one
at once instead of at its next 50 ms poll; processes (HandBrake, 7-Zip) and progress
are still polled. At most one Wake is queued at a time (see below). Finalization publishes
files for up to 100 ms per loop turn and goes on without waiting.

Measured on a 6-core/12-thread i5-12400F with 32 GB (release build, files in the OS cache):

| Batch | Before (`d0c149e`) | Fixed 1 | Fixed 8 | Auto |
| --- | --- | --- | --- | --- |
| 8 real photos (`input/`, 0.3–18 MB) | 2.18 s | 1.29 s | 0.50 s | 0.49 s |
| 300 × 640×480 PNG | 151.3 s | 3.62 s | 1.02 s | 1.13 s |
| 2000 × 640×480 PNG | ≈ 90 min (estimated) | 19.8 s | 5.4 s | 5.0 s |
| 300 × 3000×2000 JPEG | 155.6 s | 24.5 s | 4.7 s | 4.3 s |
| 2000 × 3000×2000 JPEG | ≈ 90 min (estimated) | 162.8 s | 31.2 s | 27.1 s |

Times run from Resume to Finished, finalization included. The 2000-file runs before were
stopped after 150 s (84 and 85 files done, 1.8 s per file, almost all of it checkpoint
writes) and extrapolated. Details and the checkpoint share are in
[image-conversion.md](image-conversion.md#parallel-conversion).

## Engine loop and command latency

The engine thread runs one loop: wait up to 50 ms for a message, take **every** queued
message, handle the commands in the order sent, then one tick (collect ended jobs, then
dispatch or finalize). The GUI's commands and the workers' Wakes share one queue.

- **Coalesced Wake.** A worker (or a prober thread) queues a `Command::Wake` only when none
  is queued (`coalesced_wake`: an `AtomicBool` the loop clears right before it collects, so
  a job that ends after that queues the next one). Wakes in the queue are only counted.
- **Commands first.** A command never waits for more than the part of a tick that is
  running: dispatch checks the queue before each job start and finalization before each
  published file, and hands back to the loop when a command arrived. A Pause therefore
  applies before the next start; no job starts after it.
- **No disk access for images on the engine thread.** An image's header (for its memory
  estimate) is read ahead of dispatch by four prober threads (`Prober`): dispatch asks for
  the next pending images, about twice the limit ahead, and waits, woken by the prober,
  while the next image's estimate is not read yet. The checks before a conversion
  (`prepare_job`: source unchanged, output not taken, stale staging removed) run on the
  image's worker thread; a source that changed then fails as `conversion_failed`, and an
  output found already published from its staging file (a crash before the checkpoint
  recorded it) is Staged and completed by finalization. Force stop keeps such a staging
  file (`published_kept`). The workspace and the output folder are checked once per run
  instead of at every dispatch. Video, date restore, archive and copy starts still do their
  file checks on the engine thread.

**Root cause of the unresponsive Pause** (log of a real run, 6-core/12-thread i5-12400F, 300
3000×2000 JPEGs of 11 MB on a SATA hard disk, Auto with 11 in flight): the loop handled
one message per turn and every ending image queued its own Wake. Each turn started the
free slots, and each start read the image header on the engine thread, 146 ms on average
(291 ms at most) because the disk was busy with the 11 images being read. A turn that
refilled several slots took up to 1.4 s and queued as many Wakes as it started jobs, so the
queue grew during the whole run; a Pause clicked 10 s in waited 36.6 s, behind about 300
Wakes, and was applied when nearly the whole batch had started. Closing the window seemed to
work only because closing tears the workers down.

Measured with the same harness click (temporary LOCALAPPDATA, input written past the file
cache, release build; `command_received.queued_ms`, `loop_stats`):

| | Before | After |
| --- | --- | --- |
| Pause: queued / applied (Pausing) | 36 598 ms / 36 606 ms (16 024 ms with a video first) | 0 ms / 3–10 ms |
| Pause → Paused (11 images in flight) | 36 940 ms | 0.35–1.0 s (the images in flight finish) |
| Force stop: queued / applied | 19 604 ms / 19 653 ms | 0 ms / 0.3–0.8 s (workers end their current step) |
| Tick mean / max | 120.7 ms / 1 378 ms | 0.3–0.6 ms / 19–31 ms (340 ms when a video's encode ends) |
| Job start on the engine thread, mean / max | 153 ms / 332 ms | 0.1 ms / 0.3 ms |
| Header read, mean | 146 ms (engine thread) | 410–530 ms (prober threads, four at once) |

Throughput is unchanged (about 6.5 images a second; the disk is the limit). The remaining
longer ticks are a video's: syncing its finished encode (about 300 ms on that disk, measured
when the ffmpeg remux still started in that tick) and reading its recording date before the
encode. The date restore itself took 7–9 ms per video in the end-to-end run (temp folder on
C:), including the read back.

## Checkpoints

The whole session is written as compact JSON through a 64 KiB buffer into a temporary file
that is flushed (`sync_all`) and then replaces the checkpoint. Before, serde_json wrote
pretty-printed JSON straight to the file, one system call per token: 120 ms per write with
300 jobs, 830 ms with 2000, three writes per file. Buffered, a write takes about 4.5 ms
(300 jobs) and 9 ms (2000 jobs); compact instead of pretty saves another 10 % in time and
size (1.65 MB for 2000 jobs). Writing only the changed jobs was not worth a new format at
that cost.

**Throttling.** Steady progress — an image or copy finished or failed, a file or empty
folder published — is written with the next write, at most once a second
(`Actor::save_later`). Starting a job needs no write at all (a restored Running job is
Pending anyway). Written at once (`Actor::save`): every command (Start, Resume, Pause,
Force stop, Retry, Edit setup, close, a changed shutdown or Parallel images setting), batch state changes (Running → Finalizing →
Finished, Pausing → Paused, errors that pause the batch), every video, date restore and archive
step, archives appended after Start, and the completion marker. A batch of 2000 small
images now writes about 10 checkpoints (51 ms in all, 0.9 % of 5.5 s) instead of 6000.

**Crash semantics.** A crash loses at most a second of progress records, never a file:

- An image or copy that is staged on disk but not yet recorded as Staged is Pending after a
  restore (Running becomes Pending). Before a job starts, `prepare_job` removes whatever
  staging file it has, complete or partial, so the converter's `create_new` never meets a
  stale file and the job is converted again.
- A published file whose Completed state is not yet written keeps its staging hard link:
  staging files of published jobs are removed only after the write that records them
  Completed. After a crash the checkpoint says Staged, the staging file exists, and
  finalization finds the output already linked to it and marks it Completed.
- A video's encode (before its date is restored, so a crash resumes with only the restore),
  archives and every state change are written at once, as before.

## Completion sound

The setup sidebar includes Play sound when batch finishes, a repeat count (1–10),
and Test sound. The completion sound is embedded in the executable. Windows audio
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

## Keep the PC awake

With **Keep the PC awake while a batch runs** on (the default), the UI thread calls
`SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)` while the batch is Running,
Finalizing or Pausing, and `ES_CONTINUOUS` alone as soon as it is not, or the setting is
turned off (`power::keep_awake`, `power::needs_awake`). Windows then does not apply its
idle sleep timer, so an overnight video encode is not suspended halfway; the display can
still turn off, and a user-initiated sleep or a laptop lid still applies. The request
belongs to the UI thread and ends with the process. Each change is logged as `keep_awake`
(`on`, and `error` when Windows refused).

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
[porting-milestones.md](history/porting-milestones.md#4-shut-down-when-the-batch-finishes--done).

## Video recording date and modified time

HandBrakeCLI 1.8.1 replaces `creation_time` with the encode time. Before each encode the
engine reads the source's date in the app, the way ffprobe reports it (format first, then
the first video stream; MP4/MOV, MKV/WebM and AVI), and stores it in the job. After a
dated video is encoded, the job is checkpointed at the `Metadata` step and the date is
written into the staged MP4 in place: the creation and modification time of `mvhd` and of
every track's `tkhd` and `mdhd`, as ffmpeg's muxer wrote them. Size, the other bytes and the
position of `moov` do not change, so a web-optimized encode stays web-optimized. The engine
reads the result back before the job is Staged. A source without a date is published as
encoded; a source that cannot be read fails before encoding. A failed restore fails the job:
the encode is kept and **Retry failed** runs only the restore, unless the encode is damaged,
then it is discarded and encoded again. No tool is needed or checked for this. Containers,
rules, the patch and its differences from the former ffmpeg remux:
[video-metadata.md](video-metadata.md).

**Keep original modified time** (Output organization, off by default) gives each
published image or video the source's modified time. It is set on the staged file just
before the hard-link publication; a failure is a warning, not a job failure. Details,
retry semantics and the divergence from legacy are in
[porting-milestones.md](history/porting-milestones.md#3-restore-video-creation_time-metadata--done).

## Convert Off (copy-only)

With **Convert** off, Start batch plans a copy of each input file, including
non-media files. Each copy keeps its extension. System files (`desktop.ini`, `Thumbs.db`, `ehthumbs.db`,
`.DS_Store`) are skipped and the queue says how many. Re-organize and Rename apply as with conversion, and
non-media files share their counters, as in the legacy app. Empty folders are created
too; with Re-organize only empty first-level folders remain. No HandBrake is needed or
checked. A copy runs on a worker thread in the engine's
converter slot, stages as `<job UUID>.copy`, keeps the source's modified time whatever
**Keep original modified time** says, and is published by the same hard link after
Finalizing. Pause waits for the current copy; Force stop ends it within one 1 MiB
buffer and removes the partial file. The queue shows a COPY badge and copy progress;
the Images and Videos tabs list copies by extension, other files under All files only.
Behavior, the empty-folder rules and the divergences from legacy are in
[porting-milestones.md](history/porting-milestones.md#5-convert-off-copy-only--done).

## Archive extraction

**Scan input** counts media and discovers archive sets in Input and its
subdirectories. **Extract archives** handles ZIP, 7z, RAR, TAR, and gzip-, bzip2-,
or xz-compressed TAR with 7-Zip. Multi-volume sets appear as one job. The app
rechecks Input at extraction time.

Each job extracts to an owned workspace beside Input. It publishes the extracted
folder beside the original archive and moves its original volumes into the
separate **Archived originals** directory, preserving their paths relative to
Input. Existing conflicting folders or archived volumes are preserved. The
checkpoint and per-archive receipt allow an interrupted move to be resumed.

Failed jobs are shown in the queue. Resolve their errors and select **Retry
failed**. The app scans Input again after extraction and enables **Start batch**
when all archive sets have been handled. **Start batch after extraction** starts
processing when extraction succeeds and Output is configured, subject to the
usual output confirmations and tool checks.

**Archive passwords.** The app tries each encrypted archive without a password
first and then tries the vault entries in order. Passwords go to 7-Zip through
stdin. The vault is a local JSON file with a `passwords` array, stored by default
under [the application data folder](#data-locations). Use **Archive passwords**
to add or remove entries, then retry failed archives. An unreadable vault is
reported without disclosing its contents.

### Listing archive contents

The Input inventory can show what an archive set holds before it is extracted, from 7-Zip's
technical listing (`7z l -slt`: each entry's path, size, folder flag and encryption,
`archive::read_listing`). Opening an archive row sends `Command::ListArchives` with that
set's first volume; **List all archives**, on the amber banner left of **Extract archives**,
sends every set the scan found (`Inventory::archives`) that is not listed yet. Nothing is
listed during a scan.

**One archive at a time, off the engine thread.** The engine keeps the archives in a queue
and lists one on a short-lived thread of its own (`contents::Running`), as the mover moves
files: the thread wakes the loop when it ends, and every tick sends `Event::ArchiveListing`
(the archive, the attempt of all attempts, the archives waiting) when that changed. 7-Zip
runs there with `worker::capture_until`, so a stop kills the process at once. Each archive
ends in `Event::ArchiveListed` with its `contents::ArchiveContents` (the entries, files,
images and videos by name, their unpacked bytes and the unpacked bytes of all files) or an
`archive::Failure`.

**Passwords as extraction tries them.** Each archive is listed with `archive::Attempts`:
without a password (an explicit empty `-p`), then each vault password, read from the vault
for that archive and written to 7-Zip's stdin as a `Secret`, while the listing fails as
Password required, which happens only when the headers are encrypted. An archive whose
entries alone are encrypted lists without a password, and its encrypted entries carry a lock
in the tree. When a password lists encrypted headers it is the right one: the engine keeps
it in memory for that archive (path, size, modified time) in the same place extraction keeps
the password that worked (`Actor::remembered`), so a later **Extract archives** starts with
it and repeats no attempt. A password is never logged, shown, sent in an event or cached.

**What is not listed.** A compressed tar (`.tar.gz`, `.tar.bz2`, `.tar.xz`) would only show
the inner tar (`Format::lists_entries`); its row says so and does not open. A later volume of
a set is listed with the first volume and does not open either; its row names the set's first
volume. A set whose first volume is missing says so in its row.

**Cache.** Results stay in the engine's memory per archive with the size and modified time
it had: the contents, and a damaged archive, which fails the same way until it changes.
Closing and opening a row asks again and is answered from the cache at once, without 7-Zip.
A failure that a change elsewhere can fix (Password required, 7-Zip not set up, other
errors) is not cached, so opening the row again after adding a password lists it again. A
new scan keeps the entries whose archive is still in Input unchanged, drops the others, and
sends the kept results after `Event::InputScanned`, since the GUI builds a new tree. Nothing
of it is checkpointed.

**Gating and stopping.** `ListArchives` is refused (each archive answered as Stopped, with an
error notice) while a queue is open (a session that is not Finished or Stopped, jobs in
flight, or a plan waiting for an answer) and while files move. **Stop** on the banner sends
`Command::StopListing`; a scan, Plan, Start batch, Extract archives, Restore queue, Resume,
Retry failed and closing the window stop the listing the same way: 7-Zip is killed, the
archives waiting are dropped, and each is answered as Stopped, so their rows can be opened
again. Neither command counts in `Event::Handled`, so the inventory stays usable meanwhile.

**In the tree.** While an archive waits its row says *Waiting*; while 7-Zip lists it,
*Listing… (attempt 2 of 7)* with a spinner. Once listed, the row shows *48 images · 2 videos
· 311.0 MB unpacked* and opens to the archive's folders and files in the same row style as
Input's (icons by kind, sizes right-aligned, subfolders that open, only the rows in view
drawn). The subtree is built once when the listing arrives (folders that appear only in paths
are made, linear in the entries), so an archive of tens of thousands of entries scrolls like
the rest. A failure shows in the row instead: *Password required* with **Manage passwords**
(the Archives settings), *Corrupt or unsupported*, *7-Zip not set up* (opens the tool
setup), or *Could not be listed* with the message on hover. The header's Images/Videos badge
then gains *(+N in archives)* and the size beside it the unpacked size of those images and
videos, counting listed archives only. While List all runs the banner shows *Listing 12/30
archives* and **Stop**; afterwards it says how many archives need a password, if any.

Each listing logs `archive_listed` (see [diagnostics](debugging.md)).

See the [workspace lifecycle](temporary-workspace.md) for recovery details.
Older saved queues can still use the combined extraction and batch flow. See
the [migration notes](history/porting-milestones.md#6-auto-extract-archives-and-password-vault--done)
for its behavior.

## Checks

```powershell
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets -- --test-threads=2
python -m unittest discover -s scripts/tests
```

The default tests use temporary folders and synthetic inputs. The flooded-engine test checks
that each command waits and is handled within 100 ms, the [command
latency](#engine-loop-and-command-latency) a desktop gets; when `CI` is set, as on GitHub
Actions, it allows 500 ms, because a shared 2-vCPU runner schedules the test's 30+ threads.
Some subprocess fixtures and the launcher and log query smoke tests use Python's standard
library. The planner and pipeline tests compare against recorded
[output trees](../tests/fixtures/README.md). The [image conversion guide](image-conversion.md)
also describes an optional comparison with Pillow.

The opt-in HandBrake tests use FFmpeg to generate a clip and HandBrakeCLI to
check encoding progress, video dates, and preset import. When available,
ffprobe provides an independent metadata comparison.

```powershell
$env:BATCH_MOVER_HANDBRAKE = 'D:\HB\1.11.2\HandBrakeCLI.exe'   # optional
cargo test --test pipeline -- --ignored real_handbrake
```

The setup download is tested against a local HTTP server on 127.0.0.1 (success, progress,
resume, a server without ranges, cancel, server errors, a truncated body, a hash mismatch
and zips with unsafe paths); normal test runs make no other network calls. One opt-in test
downloads the pinned asset from GitHub, verifies, extracts and runs it:

```powershell
cargo test --lib -- --ignored real_handbrake_download
```

The opt-in archive tests use a real 7-Zip. If `C:\Program Files\WinRAR\Rar.exe`
is available, the tests also generate RAR fixtures.

```powershell
cargo test --test pipeline -- --ignored real_7zip
```
