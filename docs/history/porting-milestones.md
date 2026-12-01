# Python-to-Rust porting milestones

The legacy Python app (`src/`) still has features the Rust engine (`src-rust/`) lacks.
This file orders the remaining port work. Behavior rules that already exist live in
[legacy-parity.md](legacy-parity.md) and still apply. In particular: plan before work,
and never overwrite or auto-delete existing output. Python is no longer used at runtime:
images are converted in Rust (see [image-conversion.md](../image-conversion.md)); Python
remains a development dependency for the tests that compare against the legacy modules.

Order is by value per effort. Milestone 6 landed in two rounds: extraction first, then
the password vault.

| # | Milestone | Size | Status |
| --- | --- | --- | --- |
| 1 | Open source/destination folders | Small | Done (`5e19835`) |
| 2 | Live video progress and ETA | Small–medium | Done (`d378e5d`) |
| 3 | Restore video `creation_time` metadata | Medium | Done (`6078ca8`; in-app restore without ffmpeg `40839e2`) |
| 4 | Shut down when the batch finishes | Medium | Done (`6c58d46`) |
| 5 | Convert Off (copy-only) | Large | Done (`1908755`) |
| 6 | Auto-extract archives and password vault | Largest | Done (round 1 `cf24cb7`, round 2 `25221db`) |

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
- After **Edit setup** the closed queue still lists its jobs as Pending, the footer says
  "Ready to scan", and **Restore queue** silently brings back the settings the queue was
  scanned with, even if the sidebar now differs. Mark the list as a previous scan and warn
  (or load the queue's settings into the sidebar) before restoring.

Fixed outside a milestone:

- The Pillow worker read its UTF-8 request through text-mode stdin, which Python decodes
  with the ANSI code page (cp1252 here), so images whose source path contained non-ASCII
  characters (e.g. `魔女 1.png`) failed with "No such file". It then read
  `sys.stdin.buffer`. The worker is gone since roadmap item 3; the in-process converter
  takes the path directly, and `cjk_paths_convert_and_the_source_is_released` in
  `src-rust/image_convert.rs` keeps the case covered.

UI improvement after milestone 6:

- **Queue grouped by first-level parent** — done. The queue opens on one row per folder,
  archive and "Root files", with a drill-down per group, the tabs as filters and **Show
  current**; see [rust-engine.md](../rust-engine.md#conversion-queue). Later: per-group
  actions (retry failed in this folder, open its output folder).

Next: toward an installable app (agreed order):

1. **Remembered user settings** — done (`082d48d`). `%LOCALAPPDATA%\BatchMover\settings.json` holds the
   sidebar choices as defaults for the next scan: last input/output folders, Convert,
   Auto-extract, JPEG quality, dimensions, preset, Re-organize, Rename, Keep original
   modified time, completion sound, the shutdown *delay*, Parallel images, the vault
   location, tool paths only where the user overrode discovery, window size/position and
   collapsed sections. The shutdown *checkbox* is deliberately not remembered and always
   starts off, so a later batch cannot power the PC off by surprise. A restored queue keeps
   its own session settings; `settings.json` only seeds new scans: a sidebar value becomes
   remembered when the user changes it, and all of them when the user scans. After **Edit
   setup** the sidebar keeps the queue's settings. Saved at most once a second while
   something changes and on close, atomically; a corrupt file is renamed to `.bad` (older
   ones kept), defaults load and a notice says so; unknown and new fields are tolerated
   (`version` 1). The preset and vault are stored like tool overrides, only when they
   differ from the default, so item 2 can move the defaults. A stored position off every
   monitor is ignored. Also fixed: opening the **Parallel images** dropdown (or any click
   in the setup column) could scroll the column away, through egui's drag-to-scroll; the
   setup column and queue lists now scroll by wheel and scroll bar only. See
   [rust-engine.md](../rust-engine.md#remembered-settings).
2. **Installer-ready default paths** — done (`67415b2`). The app writes nothing
   beside its executable: settings, the checkpoint with its lock and `pending-shutdown.json`,
   logs, the default vault and the fallback preset are in `%LOCALAPPDATA%\BatchMover`;
   batches write only to the destination, its `.batch-mover-temp` workspace and the system
   temp folder. Every write path and where it goes: the table in
   [rust-engine.md](../rust-engine.md#data-locations).
   - *Vault:* the default is `%LOCALAPPDATA%\BatchMover\archive_passwords.json`, created from
     the embedded `config\archive_passwords.example.json` (no template file beside it). At
     startup, when `settings.json` names no vault, the new default is missing and the former
     default `<app>\config\archive_passwords.json` exists, its bytes are copied over
     atomically, the original is kept, `vault_migrated` is logged (paths only) and a notice
     shows once. A vault chosen in the settings (this machine: the Python app's) is left
     alone; `null` keeps meaning "the default", now the data folder. *(decision)* When the
     copy fails, the former file stays the default for that launch (its passwords are still
     tried; adding one may fail in a read-only folder), a notice says so and the copy is
     retried at the next start. A queue restored from a checkpoint that recorded the former
     default uses the copy (`restored_vault_mapped`). A relative vault path is refused: it
     would be written into the working folder.
   - *Presets:* still read from `<app>\config\` (read-only is fine); the embedded fallback
     copy stays in the data folder. **Video preset** Browse starts in `<app>\config` unless
     the field names an existing preset elsewhere.
   - *Checkpoint:* always `%LOCALAPPDATA%\BatchMover\rust-session.json`, lock beside it.
     *(decision)* The development special case (`sessions\rust-session.json` while one
     existed) is removed rather than kept for checkouts: settings were already in the data
     folder, so a checkout split its state between two folders, logs followed the checkpoint
     into `sessions`, and the choice depended on a file existing. An existing one is copied to
     the data folder once (`checkpoint_migrated`, notice), when that has none; a failed copy
     uses the old one for that launch. Logs and `pending-shutdown.json` under `sessions` are not
     copied. `scripts\query-logs.ps1` now always defaults to the data folder's `logs`.
   - *Default folders:* without remembered folders a development checkout keeps
     `<checkout>\input`/`output`; an installed copy starts with both fields empty and the
     existing "Choose your folders, then scan to preview the batch." *(decision)* Empty
     rather than Pictures: the app takes videos and archives as well as photos, and a
     prefilled Pictures would make Scan read (and Auto-extract unpack) a large personal folder
     the user never picked. Remembered folders are unaffected.
   - The data folder comes from `LOCALAPPDATA` (else `XDG_DATA_HOME`); without either the app
     reports an error instead of falling back to its own folder.
   - Tests: `vault.rs` (copy once, override untouched, existing default untouched, failure
     reported and original kept, no temporary file, creation from the embedded template only,
     relative paths refused), `runtime.rs` (an installed copy writes nothing under its folder,
     checked by a tree snapshot after creating the lock, logs and a vault; fallback preset in
     the data folder; default folders for a checkout and an installed copy; checkpoint copied
     once and the old one used when that fails; vault copy and failure through `Locations`),
     `ui.rs` (`restored_vault`). Read-only install check (scratch, not in the repo): the
     release exe, `config\*.json` and a fixture old vault in a folder the user may not write
     to (deny ACL plus read-only files), a temporary `LOCALAPPDATA`; the real exe started and
     closed twice, and between them a harness running the real `ui::App` from that folder
     scanned an image, a text file and a password zip, converted, added a vault password,
     retried, changed Convert and the destination, closed, reopened and copied a batch.
     The folder tree was byte-identical afterwards.

   For items 4 and 5: the installer must ship `Batch Mover.exe` and `config\*.json` (the four
   presets; the app reads `config\NVENC 1080p30 35Q.json` as the default and falls back to its
   embedded copy). `archive_passwords.example.json` and `Complete.wav` are embedded and need
   not be shipped; never ship a filled `archive_passwords.json`. `bin\7z.exe` with
   `bin\7z.dll` and 7-Zip's `License.txt` are bundled (found before Program Files and PATH;
   see item 4). HandBrakeCLI is not shipped: setup downloads it into the data folder. The install folder
   may be read-only and needs no write permission. Uninstall should leave
   `%LOCALAPPDATA%\BatchMover` alone unless the user asks (settings, the queue, logs and the
   vault live there). Tool paths chosen in first-run setup (item 4) belong in `settings.json`
   as overrides, as today.
3. **Research a Rust replacement for the Pillow worker** — done. Images are
   converted in the app by `src-rust/image_convert.rs` (`image` + zune-jpeg decoding,
   Pillow `thumbnail` semantics on fast_image_resize, jpeg-encoder with a lossless Huffman
   optimization pass); on the 32 benchmark samples the total size is +0.16 % against
   Pillow (16-bit grey PNG excluded), with identical dimensions and EXIF. Python is no
   longer needed at runtime. Research, results and the deliberate differences:
   [image-conversion.md](../image-conversion.md). Stage 2 — done: checkpoints
   are buffered compact JSON written at most once a second during progress (state changes
   at once), and images and copies convert in parallel under an adaptive limit that yields
   to other programs and free memory; videos and archives still run alone. A batch of 300
   3000×2000 JPEGs went from 156 s to 4.3 s. See
   [rust-engine.md](../rust-engine.md#parallel-image-and-copy-jobs) and
   [image-conversion.md](../image-conversion.md#parallel-conversion). Follow-up — done:
   Pause and Force stop answer within milliseconds during a parallel run on
   a busy hard disk (they waited up to 36 s behind the workers' wake-ups), the Pausing
   status names the file it waits for, and Parallel images stays editable while a queue
   runs. See [rust-engine.md](../rust-engine.md#engine-loop-and-command-latency).
   Follow-up — done: JPEGs that zune-jpeg mis-decodes or refuses (e.g. separate scans) convert
   through jpeg-decoder; see [image-conversion.md](../image-conversion.md#jpeg-decoders-and-layouts).
4. **First-run setup** — done (`e49c3ca`). Only HandBrakeCLI is still needed from outside
   the app: Python is gone since item 3, and ffmpeg/ffprobe since the recording date is
   restored in the app (milestone 3 follow-up, [video-metadata.md](../video-metadata.md)).
   *(decision)* 7-Zip (`bin\7z.exe`, `bin\7z.dll`) is bundled in the installer. HandBrakeCLI
   (GPL) is downloaded at setup from the official release, a pinned version whose SHA-256 is
   checked before anything is extracted or run, into
   `%LOCALAPPDATA%\BatchMover\tools\HandBrakeCLI\<version>\` (no admin rights, no conflict
   with a system install). A path the user chooses goes into `settings.json` as an override,
   as before. Details: [rust-engine.md](../rust-engine.md#conversion-tools-and-first-run-setup).
   - *Status model* (`src-rust/tools.rs`): per tool Found (path, version from a real
     `--version` / `7z i`, source: chosen, app-managed, bundled, system, PATH), Missing or
     Broken. Discovery order: user override > app-managed pinned HandBrakeCLI > other
     app-managed versions > system install (Program Files, `%LOCALAPPDATA%\Programs`) > PATH;
     for 7-Zip user override > bundled `bin\7z.exe` > system > PATH. Overrides are still
     stored only when they differ from discovery (now without case on Windows).
   - *Setup window* (`src-rust/ui/setup.rs`): opens at start while `settings.json` has no
     `tools_setup` (so existing users see it once; on this machine both tools are Found and
     Continue closes it), and from Advanced (Set up tools…) or the action bar. HandBrakeCLI
     row: Download v1.11.2 (25.7 MB), Locate…, Skip; 7-Zip row: Locate… when missing.
     Continue stores `tools_setup` `done` or `skipped`. *(deviation)* The key is
     `tools_setup`, not `setup`, because `setup` already holds the sidebar choices.
   - *Download* (`src-rust/download.rs`): ureq 3.5 with rustls/ring and webpki roots (no
     OpenSSL, env proxy honoured, WinINET proxy not read), streamed to a `.part` file with
     progress, Cancel, 20 s connect / 30 s read timeouts, three resumed retries; SHA-256
     before the zip is opened; `zip` 9 with zlib-rs inflate, every entry name checked first,
     only `HandBrakeCLI.exe` and `doc\` kept; the staged `--version` must report the pinned
     version; atomic rename into place. Binary size: the release `batch-mover.exe` grew from
     12,663,808 to 15,236,608 bytes (+2,572,800 bytes, about +20 %: rustls with ring and the webpki roots, ureq, zip with zlib-rs, sha2).
   - *At scan* (`engine::tool_needs`): HandBrakeCLI is now checked when the plan has videos
     (the former known issue), before any folder is created; a failing tool (HandBrakeCLI or
     7-Zip) asks instead of refusing: Download/Locate… (scan again with the new path),
     Continue without videos/archives (planned Failed as "not set up"; Retry failed takes
     them once the tool works), Cancel. *(decision)* Archives without 7-Zip are Failed
     archive items (`ToolMissing`), not ordinary files, so the reserved folder name and Retry
     keep working and an archive is never published as a file while Auto-extract is on.
   - *Pinned release:* HandBrakeCLI **1.11.2**, the newest stable release (2026-06-07;
     `gh api repos/HandBrake/HandBrake/releases/latest`). Asset
     `https://github.com/HandBrake/HandBrake/releases/download/1.11.2/HandBrakeCLI-1.11.2-win-x86_64.zip`,
     25,721,458 bytes, SHA-256
     `80bfe8d5f5d11cc3ef76b834add3ed4e82dee6523ffeb435c283f88b1a21f09d`. Source of the hash:
     the official list at <https://handbrake.fr/checksums.php>; GitHub's asset digest is the
     same value. An ARM64 asset exists (`HandBrakeCLI-1.11.2-win-aarch64.zip`, 19,316,730
     bytes, `708ac040bf1ca41d46dbe5f355b588863d60366a67072a974e6829c314ac060d`) and is pinned
     for an `aarch64` build (untested here). With 1.11.2 all `real_handbrake` tests pass,
     including the new one that encodes with each of the four presets in `config\` (the
     NVENC presets and the old-format `NVEC-28`/`NVEC-35`). The zip holds `HandBrakeCLI.exe`
     and `doc\` (`AUTHORS.markdown`, `COPYING`, `LICENSE`, `NEWS.markdown`, `README.markdown`,
     `THANKS.markdown`).
   - *Bumping the pin:* take the newest stable release from
     `gh api repos/HandBrake/HandBrake/releases/latest` (asset `HandBrakeCLI-<v>-win-x86_64.zip`
     and `-win-aarch64.zip`), copy each SHA-256 from <https://handbrake.fr/checksums.php> and
     compare it with GitHub's asset digest, and set `version`, `file`, `url`, `sha256` and
     `size` in `tools::HANDBRAKE_X64` / `HANDBRAKE_ARM64`. Then download the asset, check its
     hash, extract it and run `cargo test --test pipeline -- --ignored real_handbrake` with
     `BATCH_MOVER_HANDBRAKE` pointing at it (all four presets must import), and
     `cargo test --lib -- --ignored real_handbrake_download`. Users who downloaded the old
     pin keep using it (app-managed versions are found newest first) until setup downloads
     the new one; the old folder is not removed.
   - Tests: `tools.rs` (discovery order for both tools in isolated folders, sources, status
     with a fake check, versions parsed from real output, batch-file stand-ins for the real
     check), `download.rs` (a local HTTP server: install with progress, resume after a drop,
     restart without range support, resume of an earlier `.part`, 503 retried and 404 not,
     truncated bodies, cancel, hash mismatch with nothing extracted or run, `../`, `/`, `C:`
     and missing-executable zips refused, a staged executable that fails its check, atomic
     replacement of a folder; one opt-in real download), `settings.rs` (flag absent in older
     files, written at once, unknown value tolerated), `engine.rs` (the question for videos
     and for archives, Cancel creates nothing, Retry with a located path, Continue plans them
     Failed, Retry before Start, a video failing without the tool, SetTools then Retry
     converting the video through a batch-file HandBrakeCLI, archives re-extracted after
     7-Zip works, extracted videos failed with a notice), `ui/setup.rs` (question wording,
     row actions, how setup closes), `tests-rust/pipeline.rs` (the question and Continue
     through the real engine; every bundled preset with the real HandBrakeCLI). GUI (scratch
     harness on a copy of `ui::App`, temporary `LOCALAPPDATA`, HandBrakeCLI hidden from
     discovery): first-run window with HandBrakeCLI missing, a real download from GitHub with
     progress, the installed row, the question at scan, Continue without videos, Set up tools
     from the action bar, a second real download and Retry failed converting both videos.
5. **Installer package** — done (`73ffbf3`). Inno Setup 6 script `installer\BatchMover.iss`,
   built by `scripts\build-installer.ps1` into `target\installer\BatchMover-Setup-<version>.exe`
   (plus `BatchMover-<version>-portable.zip` from the same stage folder). Details, release steps
   and signing: [installer.md](../installer.md).
   - *Install:* per user without admin rights (`PrivilegesRequired=lowest`) into
     `%LOCALAPPDATA%\Programs\Batch Mover`; Start menu shortcut, desktop shortcut as an unchecked
     task, **Launch Batch Mover** on the finished page; x64 (`x64compatible`), Windows 10+. Fixed
     `AppId` `{F30A3D93-D446-41A7-8589-B9C70111610B}`, never to be changed. The version comes
     from `Cargo.toml` only. No Python runtime, ffmpeg or ffprobe is installed or bundled.
   - *Shipped:* `Batch Mover.exe`, the four `config\*.json` presets (`archive_passwords*.json`
     excluded twice: by the build script, which fails if one is staged, and by the `[Files]`
     entry), `bin\7z.exe`, `bin\7z.dll`, `bin\7-Zip-License.txt` and `THIRD-PARTY-NOTICES.txt`
     (7-Zip's licenses with the unRAR restriction; HandBrakeCLI is GPL, downloaded by first-run
     setup from the official release and not bundled). The repository has no license of its own
     yet, so the wizard has no license page; a root `LICENSE*` would be shipped and shown.
   - *Running app (decision):* the Restart Manager could not close the app (it does not exit on
     the end-session messages), so Setup and the uninstaller post `WM_CLOSE` to a Batch Mover
     window whose process runs `{app}\Batch Mover.exe` and wait up to 20 s; the app closes as
     through its close button. The Restart Manager stays the fallback; `force` is not used, so a
     running batch is never killed. An upgrade over a running app closed it and kept the data.
   - *Uninstall:* `%LOCALAPPDATA%\BatchMover` (settings, checkpoint, logs, vault, downloaded
     HandBrakeCLI under `tools`) is kept unless the user answers Yes to "Also delete your settings,
     password vault, logs and downloaded tools?" (No is the default) or passes `/DELETEDATA`. The
     folder is taken from the `LOCALAPPDATA` environment variable, as the app does. Output folders
     are never touched.
   - *Verified* in a sandbox (`/DIR` to a temporary folder, `/NOICONS`, temporary
     `LOCALAPPDATA`/`APPDATA`): install, the installed exe run twice under a deny-write ACL on the
     install folder (first-run setup showed 7-Zip 26.06 as bundled; the folder was byte-identical
     afterwards), upgrade over the running app, and four uninstalls (silent and interactive, with
     and without deleting the data). The only registry key written was the HKCU uninstall entry,
     removed by each uninstall.
   - *Open:* code signing (SmartScreen shows "Unknown publisher"), an arm64 build, auto-update,
     and a generated notice list for the statically linked Rust crates.

   The root `install.bat` belongs to the legacy Python app (Python packages, UnRAR, HandBrakeCLI
   and ffmpeg for `src\convert_video.py`) and is not the installer.

Candidate, not scheduled: pause a running encode in place through HandBrakeCLI's
interactive `p`/`r` over a ConPTY (see
[handbrake-native-pause-research.md](handbrake-native-pause-research.md)); an encode
still restarts after app close.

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

### Why a restore is needed

HandBrakeCLI 1.8.1 has no metadata passthrough option. A source tagged
`creation_time=2021-06-15T08:30:00.000000Z` at format and stream level, encoded with
the app's exact command and a bundled preset, came out with the encode time at format
level and on the video and audio streams. All bundled presets write `av_mp4` with the
first audio track only, no subtitles and no web optimization (`Optimize: false`, or
`Mp4HttpOptimize: false` in the two older exports). Images are already covered because
the image converter keeps EXIF.

**In the app since the follow-up.** The milestone first read the source with ffprobe and
remuxed the encode with ffmpeg into a second staging file. The app now reads the date and
writes it into the encode itself, in place; ffprobe and ffmpeg are no longer needed. The
containers, ffprobe's rules, the patch design and the measured differences from the remux
are in [video-metadata.md](../video-metadata.md).

### Settings

None. The date needs no tool, so there is nothing to configure under **Advanced** and
nothing to check at scan time. Sessions and `settings.json` files written while ffprobe and
ffmpeg were used still load: their `ffprobe`/`ffmpeg` paths are ignored and dropped at the
next save. HandBrakeCLI is still not checked at scan time.

### Behavior

1. Before HandBrake starts, the engine reads the **source** (`metadata::read`). The format
   value wins; the first video stream's is the fallback, as with ffprobe. The value is
   stored in the job (`Job.creation_time`, checkpointed) exactly as ffprobe would print it,
   without time zone conversion, and where it was found in `Job.creation_tag`. Nothing is
   written next to the source.
2. No date: not an error. The encode is staged and published as HandBrake wrote it. A file
   whose container is unknown is treated the same, with a warning in the log.
3. The source cannot be read (no `moov`, file in use, broken header): the job fails before
   encoding, because the app cannot tell whether the output would lose a date.
4. With a date: when HandBrake exits, the job moves to `Step::Metadata` and the checkpoint is
   written. Then `metadata::restore` sets the creation and modification time of `mvhd`, every
   `tkhd` and every `mdhd` of the staged encode to the value, in place, which is what ffmpeg's
   MP4 muxer wrote. The size, every other byte and the position of `moov` stay as HandBrake
   wrote them, so a web-optimized encode stays web-optimized without reading the preset.
5. The encode is read back: the reader must find the value at format level and on the video
   stream, to the second. Only then is the job Staged; publication is unchanged.
6. The restore takes milliseconds and runs on the engine thread, inside the tick that
   collects the encode. Pause and Force stop never wait for it and never interrupt it.

The job step (`Job.step`: `Convert` or `Metadata`) is persisted in the checkpoint, so a
crash after HandBrake exited resumes with only the restore. Older sessions load as `Convert`;
checkpoints of the ffmpeg build with a job at `Metadata` resume the same way (a partial
`.remux.mp4` they left goes with the workspace).

### Failure and retry

| Situation | Result |
| --- | --- |
| The value cannot be written (not a date ffmpeg accepts, before 1970, after 2040-02-06 in the 32-bit boxes HandBrake writes, hidden by an mdta key) or reads back differently | Job Failed (`unwritable`). The encode stays in staging, `step` stays `Metadata`. Never published without the date. |
| The encode cannot be opened or written (in use by another program, disk error) | Job Failed (`io`). Encode kept, `step` stays `Metadata`. |
| The encode is damaged (cut off, no `moov`, broken boxes) | Job Failed (`damaged`). The encode is discarded and `step` is `Convert`. |
| **Retry failed** or resume of a `Metadata` job | The kept encode is read. If it is an MP4, only the restore runs; HandBrake is not started. |
| Kept encode missing, empty, not an MP4 or damaged at that point | Logged with the reason, then a full re-encode that reads the source again. |
| Kept encode cannot be read (`io`) at that point | The encode is not judged: the job fails again and the encode stays. |
| Crash or restart during the restore | The checkpoint says Running/`Metadata`; on load it becomes Pending/`Metadata` and only the restore runs. The patch is idempotent. |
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

- Legacy read only the `v:0` stream tag. Rust reads the format value first.
- Legacy wrote `<source name>.txt` next to the source and deleted it afterwards, which
  could overwrite or delete a user's file of that name. Rust keeps the value in memory
  and in the checkpoint.
- Legacy treated a failed metadata apply as a non-fatal warning and kept the output
  without the tag. Rust fails the job, keeps the encode (unless it is damaged) and never
  publishes without the date.
- Legacy remuxed with ffmpeg, which rewrote the container (encoder tag, brands, chapter
  track). Rust changes only the time fields; see
  [video-metadata.md](../video-metadata.md#differences-from-the-former-ffmpeg-remux).

### Tests

Unit tests in `metadata.rs` use fixtures built byte by byte (no tool needed); the list is in
[video-metadata.md](../video-metadata.md#verification). Engine tests use a fake
`metadata::Media` (the reader/restore seam): the source read before encoding (format and
stream level, logged with its level), untagged and unknown sources published without a
restore, an unreadable source failing before encoding, the restore in staging before publish
with the checkpoint at `Metadata` before the encode is touched and Pause settling in the
same tick, each failure mapping (`unwritable`, `io`, a read-back mismatch: encode kept and
Retry runs only the restore without HandBrake; `damaged`: encode discarded and Retry
encodes again), a missing or damaged kept encode falling back to a full encode, an
unreadable kept encode staying, a checkpoint of the ffmpeg build resuming with only the
restore, a scan with videos needing no tool, the step and tag surviving a checkpoint round
trip, and the modified time option on and off, and a failure to set it. Opt-in tests
encode a generated clip with the real HandBrakeCLI and check the output with the reader and,
when installed, ffprobe: with a date (size and `moov` offset unchanged by the restore, `moov`
last), without a date (no restore), and with a web-optimized copy of the bundled preset
(`moov` first and still first). `date_reader_matches_ffprobe` compares the reader with
ffprobe on a folder of your videos. Run them with
`cargo test --test pipeline -- --ignored real_handbrake` and see
[video-metadata.md](../video-metadata.md#verification) for the parity check.

Known limitations (documented, not fixed):

- Videos that a build from before this milestone already staged are published
  without a restore. Their source was never read, so the app cannot know whether a tag
  was lost. Videos that were still pending or converting are read and restored normally.
- A date after 2040-02-06 cannot be written into the 32-bit boxes HandBrake 1.8.1 writes;
  such a video fails and its encode is kept.
- Value forms ffmpeg accepted beyond `YYYY-MM-DD HH:MM:SS[.f][zone]` (compact dates, `now`)
  are refused; only a free-text Matroska tag or mdta key could hold one.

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

## 5. Convert Off (copy-only) — done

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
  and no job starts HandBrake. Its path may be empty or invalid.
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
  "Copying 42%", the progress line "Now copying …", and the Pausing status line
  (*Pausing · waiting for … to finish (42%)*) works as for videos. A small file finishes before the first update.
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
- Engine: a copy batch planned and run with tools that do not exist and no call to the
  date reader (bytes, modified times, empty folder, workspace cleanup,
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

## 6. Auto-extract archives and password vault — done

Milestone 6 landed in two rounds. Round 1 extracts the archives of the source root with
7-Zip before planning; the subsections up to Known limitations describe it, updated where
round 2 changed it. Round 2 ([Round 2: password vault and retries](#round-2-password-vault-and-retries))
adds the password vault, the password attempts per archive, the vault UI and Retry failed
for archives after Start. Legacy behavior is described in
[auto-extract.md](auto-extract.md) (`src/extract.py`, `src/main.py`).

### Setting and tool

- `Config.auto_extract`, checkbox **Auto-extract archives** in a small **Archives** card
  under Folders, locked with the rest of the setup. A fresh setup starts with it on, as
  legacy did. Sessions without the field load with it off, so a restored queue keeps its
  meaning. Nothing else depends on the default: without archives in the source root a
  scan is unchanged, and no tool is checked.
- `Config.sevenzip`, **7-Zip executable (7z.exe)** under **Advanced · conversion tools**.
  Discovery: `bin\7z.exe` beside the app, then `7-Zip\7z.exe` under `%ProgramFiles%`,
  `%ProgramW6432%` and `%ProgramFiles(x86)%`, then `%LOCALAPPDATA%\Programs\7-Zip` and
  `%LOCALAPPDATA%\7-Zip`, then PATH (inherited plus the registry user/machine PATH).
  Sessions without the field load with the discovered tool.
- 7-Zip handles every format: zip, 7z, rar (RAR4 and RAR5), tar, tar.gz, tar.bz2 and tar.xz.
  UnRAR is not used. 7-Zip 26.06 on this machine lists `Rar` and `Rar5` under `7z i`, and
  the opt-in tests extract RAR5 single and multi-volume archives and classify
  header-encrypted RAR5.
- The scan checks 7-Zip only when it found archives to extract, before any folder is
  created: `7z i` must name 7-Zip and list every format the batch needs (`zip`, `7z`,
  `Rar` + `Rar5`, `tar`, and `gzip`/`bzip2`/`xz` for compressed tars), and 7-Zip must
  extract a 127-byte zip embedded in the app into a system temp folder with the same
  arguments a batch uses. A failure refuses the scan ("7-Zip is needed to extract the N
  archive(s) …, or turn off Auto-extract") and logs `archive_tool_checked` at ERROR.

### Flow and state

Extract everything first, then plan once. The output stays untouched until publication,
so plan before work still holds for the output.

1. **Scan.** Archives directly in the source root are found (non-recursive, like legacy
   `os.listdir`; regular files only, links ignored), by the legacy extensions `.zip .rar
   .7z .tar .tar.gz .tar.bz2 .tar.xz` in any case, plus the volume names below. Their
   folder names are checked (see Collisions). With at least one archive the session holds
   only archive jobs (`Kind::Archive`), `Session.extracting` is set and the batch goes
   straight to `Running`: the extraction phase. Without archives the scan plans as before.
2. **Archive job.** `input` is the archive (the first volume), `volumes` the other
   volumes, `staging` its own folder `<workspace>/extracted/<job UUID>`, and `output` the
   first-level output folder `<output>/<folder name>`. The job is checkpointed like any
   other; nothing is written into the source or the output.
3. **Dispatch**, one archive at a time in the converter slot: the archive must still have
   its scan size and modified time; a partial folder from a stop or crash is removed; then
   `7z l -slt` (synchronous, 120 s timeout). Encrypted entries or headers start the
   password attempts (round 2); entries that are links fail it as Corrupt; an unpacked size
   that does not fit fails it before extraction. Then 7-Zip extracts.
4. **Finish.** Exit code 0: the folder is verified (Safety below) and the archive is
   `Completed` ("Extracted"). Otherwise the failure is classified, the folder removed and
   the archive `Failed` with its class in `Job.failure`. A failed archive never blocks the
   others.
5. **Plan.** When no archive is pending, `planner::plan_files` plans the source tree plus
   every extracted folder, which acts as a first-level folder named after its archive.
   The queue becomes `Ready` with the archive
   jobs first and the files after them; Start converts or copies as before. A queue whose
   only result is failed archives still becomes Ready, so they are visible.
6. **Plan error after extraction** (an extracted file collides with an existing output,
   a conversion name collision inside an archive, a missing preset or video tool, nothing
   to convert): the extracted data is discarded, the queue returns to its state after the
   scan (`Stopped`, archives pending again) and the error says so. Scan again after fixing
   the cause.

`Session.extracting` (serde default false) distinguishes the phase; the states are the
existing ones. **Pause** waits for the current archive and then pauses; Resume continues
with the next archive. **Force stop** reaps 7-Zip through the job object, removes that
archive's folder and requeues it. Closing the app does the same. After a crash the
checkpoint holds the archive as Running; on load it becomes Pending, and its partial folder
is removed when it is extracted again. A Completed archive whose folder vanished while the
session was still extracting is extracted again. **Edit setup** removes the workspace and
returns the queue to its state after the scan, so Restore queue and Resume extract again.

A successful batch removes the whole workspace, extracted folders included. A finished
batch keeps it only while Retry failed can still do something.

### 7-Zip invocation

| Run | Arguments |
| --- | --- |
| Check | `7z i`, then `x -bsp1 -y -aou -bb0 -bso1 -bse2 -sccUTF-8 -p -o<temp>\out -- probe.zip` |
| List | `l -slt -sccUTF-8 -p -- <archive>` |
| Extract | `x -bsp1 -y -aou -bb0 -bso1 -bse2 -sccUTF-8 -p -o<extracted\job> -- <archive>` |
| Compressed tar | `x -so -t<gzip\|bzip2\|xz> -bsp2 -bse2 -sccUTF-8 -p -- <archive>` piped into `x -si -ttar -bsp0 -y -aou -bb0 -bso1 -bse2 -sccUTF-8 -p -o<extracted\job>` |

- Stdin is null (the pipe's second process reads the first one's output), no console
  window, all processes in one kill-on-close job object, output drained into the bounded
  tail. A compressed tar needs the pipe: `7z x a.tar.gz` only removes the gzip layer and
  writes `a.tar`, and chained types (`-ttar.gz`, `-tgzip.tar`) are not supported for
  extraction. The pipe's exit code is the first non-zero one, upstream first, because a
  damaged gzip gave the unpacking side a short stream that it accepted with exit code 0.
- `-p` with nothing after it is an explicit empty password. Without it, 7-Zip asks for the
  password on stdin: with an open stdin it was still waiting after 5 s; with stdin closed it
  exits 255 ("Break signaled"). With `-p` every encrypted fixture fails in about 0.05 s.
- `-aou` renames an entry whose name differs only in case from an earlier one
  (`A.jpg`, `a.jpg`) instead of letting Windows overwrite it. `-sccUTF-8` keeps CJK names
  intact in the output used for messages. `--` ends switches, so an archive named `-x.zip`
  is a file name.
- Progress is the newest `NN%` in 7-Zip's progress output (`-bsp1`, or `-bsp2` of the
  decompressing side), sent as `Event::Progress` (never checkpointed). A safety net stops
  an extraction whose output has not grown for 30 minutes and fails it as Other.
- With a vault password (round 2), `Extract.password` and `Archiver::list(…, password)`
  take an `archive::Secret`: the `-p` switch is left out and the password is written to
  7-Zip's stdin, which is then closed (`Conversion::start_with_input`,
  `worker::capture(…, input, …)`). The arguments, which are logged, never contain it. See
  [Password transport: stdin](#password-transport-stdin).

### Verified 7-Zip results (7-Zip 26.06 x64, generated fixtures)

| Archive | Exit code | Message (stderr) | Class |
| --- | --- | --- | --- |
| zip, 7z, rar (RAR5), tar, tar.gz/bz2/xz, `.7z.001`, `.partN.rar` | 0 | `Everything is Ok` | — |
| zip or rar, entries encrypted | 2 | `ERROR: Wrong password : a.txt` (listing: `Encrypted = +`) | Password required |
| 7z, entries encrypted | 2 | `ERROR: Data Error in encrypted file. Wrong password? : a.txt` | Password required |
| 7z `-mhe=on`, rar `-hp` (encrypted headers) | 2 | `Cannot open encrypted archive. Wrong password?` (listing fails too) | Password required |
| truncated zip | 2 | `ERRORS: Unexpected end of archive` | Corrupt |
| random bytes named `.7z` | 2 | `Open ERROR: Cannot open the file as [7z] archive` / `Is not archive` | Corrupt |
| `.partN.rar` with a volume missing | 2 | `Missing volume : vol.part3.rar`, `ERROR: Data Error : data.bin` | Corrupt |
| `.7z.001` with a part missing | 2 | `Unexpected end of archive` | Corrupt |
| damaged gzip in a `.tar.gz` | 2 (upstream) | `ERROR: Unexpected end of data : plain.tar` | Corrupt |
| zip with trailing junk | 0 | — | — |

Wrong passwords for zip and rar leave partly written files; the folder is always removed.
RAR fixtures were made with `C:\Program Files\WinRAR\Rar.exe`; the opt-in tests skip them
when it is missing.

### Failure classes

| Class | Label | When |
| --- | --- | --- |
| `PasswordRequired` | Password required | Listing shows encrypted entries, or the text has `Wrong password` or `encrypted archive` (checked first: `Data Error in encrypted file` is a password case). 7-Zip's `Enter password` prompt line is ignored. The only class that tries the next vault password |
| `Corrupt` | Corrupt or unsupported | `Can't open as archive`, `Cannot open the file as`, `Is not archive`, `Unexpected end`, `Missing volume`, `Headers Error`, `Data Error`, `CRC Failed`, `Unsupported`, `Unconfirmed start`; a missing first volume; links in the archive; a path written outside its folder |
| `ToolMissing` | 7-Zip missing | 7-Zip cannot be started (`NotFound` when listing or extracting) |
| `Stopped` | Stopped | Exit code 255 not caused by this app (Force stop requeues instead) |
| `Other` | Failed | Not enough space (checked or reported), exit code 8 (memory) or 7 (command line), no files in the archive, the archive changed since the scan, stalled, any other code |

The queue message is the class sentence plus up to about 300 characters of 7-Zip's error
lines; the log has the last 2000 characters of its output (`stderr_tail`).

### Retry

While no file has been converted, copied or attempted (`Session::replannable`: every file
job Pending at its first step), **Retry failed** extracts the failed archives again and
plans the whole queue anew. That holds in Ready, in a paused extraction, after a restore of
a never-started queue, and after Force stop of the very first file. The failed archives
become Pending, all file jobs are dropped and the files are planned again once the archives
are done. In Ready the extraction starts at once (the queue returns to Ready); in a paused
extraction it waits for Resume. Archives that were extracted are not extracted again.

Round 1 stopped there: after the first file, failed archives stayed failed. Round 2
extracts them again at any time and appends only their files; see
[Retry failed after Start](#retry-failed-after-start). Each extraction again tries no
password first, then the vault.

### Collisions and folder names

The folder name follows legacy `_dest_name_for`: `.tar.gz`, `.tar.bz2` and `.tar.xz` are
removed whole, other names as `os.path.splitext` splits them (`a.b.7z` → `a.b`). Volumes
use the set's base (`x.part1.rar`, `x.7z.001` → `x`). The scan is refused, before anything is
extracted, when a folder name:

- equals (case-insensitively) a first-level entry of the source root, file or folder, that
  is not itself part of an archive (`a.zip` beside a folder `A` or a file `a`);
- equals another archive's folder name (`a.zip` and `a.7z`, `x.tar.gz` and `x.part1.rar`);
- is not a valid Windows folder name (`CON.zip`, `name..zip` → `name.`), or is empty.

The error names both entries; `archive_collision_rejected` is logged. Renaming one of them,
or turning off Auto-extract, resolves it. A non-destructive automatic rename (for example
`a (archive)`) was not chosen: it would change the album name that Rename uses for numbering,
silently. An existing folder of that name in the output is reused like any output folder;
each file in it is still checked for no-overwrite.

### Multi-volume archives

| Pattern | First volume | Other volumes |
| --- | --- | --- |
| `name.partN.rar` (any case, `part01` style too) | number 1 | the other numbers |
| `name.7z.NNN`, `name.zip.NNN` (3+ digits) | `.001` | the other numbers |
| `name.rNN` beside `name.rar` (RAR4 naming) | `name.rar` | `.r00`, `.r01`, … |
| `name.zNN` beside `name.zip` (split zip) | `name.zip` | `.z01`, … |

7-Zip opens the first volume and reads the others itself. The other volumes are consumed:
not extracted on their own, not copied, logged as `archive_volume_consumed`, and shown in
the archive's details. A set without its first volume is a failed item (Corrupt, "The first
volume x.part1.rar … is missing") without running 7-Zip; its volumes are not copied either.
`.rNN` without `name.rar` and `.zNN` without `name.zip` are ordinary files. The last two rows
are grouped by name only: Rar 7 no longer writes RAR4 volume names and 7-Zip cannot write
`.z01` splits, so no real-tool fixture covers them.

### Planning rules

- Each extracted folder is a first-level folder named after its archive, as legacy staged
  it: Re-organize flattens its children into it, Rename numbers its direct files from 1
  (`photos/photos 1.jpg`). Locked down against the legacy modules (Tests).
- Archives in the source root that are extracted (or fail) are never planned themselves,
  nor their volumes. With Auto-extract off, and in subfolders, archives are ordinary files:
  copied in Convert Off, skipped as non-media when converting.
- Nested archives inside extracted content are ordinary files (legacy did not extract them).
- System files inside archives are skipped in Convert Off like any other system file; they
  appear in the skipped list as `<folder>/…/Thumbs.db`.
- File jobs from an archive carry `Job.archive` (the archive job's ID); their `input` lies in
  its extraction folder. Session load accepts only inputs below the folder of an archive job
  of the same session.

### Safety

- 7-Zip itself writes `../x`, `C:/x` and `/x` entries inside the target (`escape.txt`,
  `C_/abs.txt`, `rooted.txt`) and ignores tar links whose target contains `..` ("Dangerous
  link path was ignored", exit 2). It does try to create other links: an absolute tar
  symlink, a zip symlink entry and a RAR junction each gave "Cannot create symbolic link :
  A required privilege is not held by the client" here, and would be created for an
  administrator or with Developer Mode. Therefore:
  - the listing rejects archives whose entries are links: `Symbolic Link` or `Hard Link`
    set, a Unix mode starting with `l`, Windows attribute `L`, or `Link:` in
    `Characteristics` (Corrupt, "contains links (…)"), before anything is extracted;
  - after a successful run the folder is walked without following links: any symbolic
    link, junction or other reparse point fails the archive, and any entry beside the
    archive's folder in `extracted` (only job folders belong there) is removed and fails it;
  - removal never follows links (`remove_dir_all` removes a junction, not its target; a
    unit test checks a junction to an outside folder).
- Free space: the listing's unpacked size plus 64 MB must be free on the workspace volume
  (`fs2::available_space`), else the archive fails as Other with both sizes
  (`archive_space_check_failed`).

### UI

- Archives card with the checkbox and a tooltip, and the Archive passwords section
  (round 2, [Vault UI](#vault-ui)); 7-Zip and vault paths under Advanced.
- Queue: archive rows with a violet **ARC** badge, "into folder <name>", and the labels
  Pending, **Extracting 42%**, **Extracted**, or the failure label (**Password required**,
  **Corrupt or unsupported**, **7-Zip missing**, **Stopped**, **Failed**). Details show the
  archive and target folder, the volumes, and the error. A file from an archive shows
  `From <archive> › <path inside>`. Images and Videos tabs list no archives; Failed lists
  failed archives.
- During extraction the summary counts **ARCHIVES TO EXTRACT**, the progress line says
  "N of M archives extracted or failed · Now extracting: x.tar.bz2 · 32%", and the action bar
  "Extracting archives" with Pause and Force stop. The Force stop window says the partly
  extracted folder is removed and offers **Keep extracting**. Ready with failed archives
  explains Retry failed. Screenshots of the setup, an extraction in progress and a failed
  Password required item were checked with a temporary `LOCALAPPDATA`.

### Intentional divergence from legacy

- Legacy merged extracted trees into `temp` with `copytree(dirs_exist_ok=True)`, so an
  archive named like a source folder, or two archives with one name, merged silently. Rust
  refuses the scan.
- Legacy Convert Off with Auto-Extract copied the input with
  `ignore_patterns(*ARCHIVE_EXTENSIONS)`, which dropped every archive anywhere in the tree.
  Rust drops only the root archives it extracts (or failed to extract) and their volumes;
  archives in subfolders, nested ones and all archives with Auto-extract off are copied.
- Legacy treated each `.partN.rar` as an archive of its own, with its own folder (`x.part1`,
  `x.part2`, …), and copied `.7z.001` files as ordinary files. Rust groups volumes.
- Legacy extracted during the run, into a shared `temp_extract` in the app folder, after the
  output had been chosen but before anything was planned. Rust extracts into the batch
  workspace, then plans, and shows the result before Start.
- Legacy `tarfile.extractall` (Python 3.12, no filter) created the links of a tar archive,
  and both it and `zipfile` wrote a case-only duplicate over the earlier file. Rust refuses
  archives with links and renames duplicates (`-aou`).
- Legacy tried the vault passwords on every failure and reported the last error; Rust
  tries them only after Password required, stops on any other failure class, and reports
  only the count. Legacy needed UnRAR for rar; Rust uses 7-Zip.
- Legacy loaded a broken vault as empty without a word and stringified non-text entries;
  Rust reports the problem (without the contents) and fails archives that need a password
  with that reason. Legacy tried duplicates and empty entries; Rust skips them.
- Legacy masked each vault entry with one dot per character (up to 12), which shows the
  length; Rust shows the same `••••••` for every entry and asks before removing one.
- Legacy passed rar passwords on UnRAR's command line (`-p<password>`); Rust passes every
  password on 7-Zip's stdin.
- A password that worked is tried first for the same archive while the app runs; legacy
  started from the beginning each time.
- An archive named only `.tar.gz` (empty folder name) extracted into the staging root in
  legacy; Rust refuses it. `.tgz` is not an archive in either (legacy list).
- Like legacy, an archive without files fails ("contains no files") and a failed archive is
  not copied.

### Tests

- `archive.rs` unit tests: legacy folder names and formats; root-only discovery with
  `partN`/`part01`, `.001`, `.rNN`, `.zNN` grouping and a missing first volume; collisions
  with root files and folders (case-insensitive), between archives, and invalid names; the
  exact never-prompt arguments, the pipe arguments, and that a `Secret` appears in neither
  arguments nor `Debug`; listing parsing (counts, sizes, encryption, tar/zip/RAR links) from
  verbatim 7-Zip output; classification of every verified message; progress parsing; the
  space margin; post-extraction verification (stray file, junction, empty archive); the
  `7z i` format list; `NotFound` detection.
- Planner: archives become first-level folders with Rename numbering, nested and subfolder
  archives as files, system files inside archives skipped, a failed archive's files left
  out, Auto-extract off; a batch of only failed archives; collisions refused before anything
  is created; a set without its first volume.
- Engine, with a fake `archive::Archiver` (the 7-Zip seam, like `metadata::Media`): scan →
  extraction → plan → Ready → Start → output, with the tool check only for archives;
  encrypted (listing and headers) and damaged archives as failed items while the rest
  completes; retry before Start re-extracting only the failed archive and planning anew
  (round 1's notice after Start is gone, see round 2); progress events, Pause waiting, Force stop removing the folder and
  a restore extracting again; a crash with a partial folder; the scan refused when 7-Zip
  fails its check (nothing created); a missing tool, links, a path escape and a full disk;
  the stall safety net; volumes consumed; a plan error after extraction discarding the
  extracted data; Edit setup returning to the pre-extraction queue. Model/session: old
  sessions load without extraction and write no new fields for other jobs; archive sessions
  round-trip; an extracted file must name an archive of its session.
- `tests-rust/pipeline.rs`, `auto_extract_matrix_matches_the_legacy_modules`: all eight
  Convert × Re-organize × Rename combinations with `photos.zip` (CJK, nested archive, natural
  numbers, a video, a subfolder) and `月.tar.gz` beside loose files, a source folder and an
  archive in a subfolder. The reference runs the real legacy `auto_extract_archives` and the
  `main.py` copy/convert steps, then `reorganize_files`/`rename_files`. Rust plans through the
  engine (Convert On compares the plan; Convert Off runs the batch and compares the output
  tree). This test extracts with Python's `zipfile`/`tarfile` through the seam so it needs
  no 7-Zip; `real_7zip_auto_extract_matrix_matches_the_legacy_modules` repeats it with 7-Zip.
  Only difference: `Nested/deep.zip`, copied by Rust and dropped by legacy.
- Opt-in, real 7-Zip (`cargo test --test pipeline -- --ignored real_7zip`):
  every format and failure above through the engine with the CJK archive name `女巫.zip`,
  CJK names inside, a loose file, the Convert Off batch and its output tree byte for byte,
  plus that the fixture password appears in no log or checkpoint; encrypted fixtures
  failing within 5 s through the extraction step itself and extracting with the password on
  stdin; Convert On extracting `相册.zip` and converting its PNGs (with Pillow until
  roadmap item 3, now in Rust).

### Known limitations

- Listing and the space check run on the engine thread (up to 120 s); commands, including
  Force stop, wait meanwhile. Listing is fast for zip, 7z and rar.
- A compressed tar's listing shows only the inner tar, so its links are not seen in advance;
  7-Zip still ignores `..` link targets and the post-check rejects any link, but a link
  exists in the workspace while that archive extracts. The unpacked size is gzip's stored
  size (modulo 4 GiB) or xz's; bzip2 reports none, so no space check.
- Convert Off copies extracted files into staging again, so the workspace briefly needs about
  twice the unpacked size; the space check covers the extraction only.
- An error when planning after extraction discards the extracted data; fixing a tool path
  means extracting again.
- Progress is 7-Zip's percent for the current archive; no ETA.

### Round 2: password vault and retries

Round 2 adds the password vault, the password attempts per archive, the vault UI and
Retry failed for archives after Start. Decisions taken with the user are marked
*(decision)*.

#### Vault file and location

- Same format as legacy `src/password_vault.py` *(decision)*: a JSON object
  `{"passwords": ["…", …]}`, passwords in plain text, in the order they are tried. Saved
  atomically (`vault::save`: a `.tmp` file in the same folder, flushed and synced, then
  renamed over the vault), written as `json.dump(…, indent=2, ensure_ascii=False)` writes
  it, so both apps can read and write one file. Other keys are dropped on save, as legacy
  does.
- Created when a password is added and the file is missing (`vault::ensure`). Round 2
  copied `archive_passwords.example.json` beside it (legacy `<name>.example<ext>`), else the
  skeleton `{"passwords": []}`; since roadmap item 2 the template is embedded in the
  executable. Reading never creates the file: a missing vault is an empty vault.
- Location: `Config.vault`, **Archive password vault (JSON)** under **Advanced ·
  conversion tools**, locked with the setup like the other paths *(decision)*. The default
  was `<app root>\config\archive_passwords.json` (for the Rust worktree its own `config/`,
  which `.gitignore` already covers); since roadmap item 2 it is
  `%LOCALAPPDATA%\BatchMover\archive_passwords.json`, copied once from the former default.
  Sessions written before round 2 load with the current default. During the migration, point it at the Python app's vault to share it, for
  example `E:\Batch Rename - Mover\config\archive_passwords.json`; the field's note says so.
- Validation (`vault::load`): a folder, an unreadable file, text that is not UTF-8, JSON
  that does not parse, a value that is not an object with a `"passwords"` list, or an entry
  that is not text is an error naming the file and the problem ("not valid JSON (line 1,
  column 27)", "Entry 2 of \"passwords\" … is not text"), never its contents. serde's own
  messages are not used because they can quote values. A UTF-8 byte order mark is
  accepted. The field and the Archive passwords section show the error inline. A scan
  that finds archives able to take a password (not compressed tars) also reads the vault
  once: a file that exists but cannot be read gives a notice, "Archive password vault can't
  be read: <reason>. Archives that need a password will fail until it is fixed.", and the
  `archive_vault_unreadable` record; the scan goes on. A missing vault is an empty one and
  gives no notice.
- Adding trims leading and trailing spaces and skips a password already in the vault, as
  legacy `_add_vault_password` did, and refuses one with a line break (7-Zip reads the
  password as one line). Removing names the entry by position and is refused when the
  file changed on disk since the list was shown, so the wrong entry is never removed.

#### Attempts per archive

`archive::Attempts` sets the order; `Actor::start_archive` and `next_attempt` run it.

1. When an archive is dispatched, the vault is read again (so a password added since the
   scan is tried). An unreadable vault matters only if the archive turns out to need a
   password.
2. The order is the legacy `try_extract_archive` order *(decision)*: without a password
   first, then each vault password in list order. Empty entries, entries with a line break
   and duplicates are left out. Compressed tars (`.tar.gz/.bz2/.xz`) have no encryption and
   run once, without a password.
3. Each attempt starts from an empty folder (the previous attempt's partial files are
   removed), lists the archive with that password, then extracts with it:
   - The listing without a password shows encrypted entries: that attempt is Password
     required at once, without extracting.
   - Encrypted headers (7z `-mhe`, rar `-hp`): the listing itself fails as Password
     required for every wrong password, so a wrong password costs one short `7z l` run, and a
     listing that succeeds proves the password before anything is extracted.
   - Encrypted entries: 7-Zip cannot check the password in the listing, so the extraction
     runs and fails with `Wrong password` (zip, rar) or `Data Error in encrypted file.
     Wrong password?` (7z).
4. Only `PasswordRequired` moves on to the next password (`archive::retries`). Corrupt,
   ToolMissing, Stopped and Other end the attempts *(decision)*: a damaged archive is not
   tried with every password. 7-Zip prints `Enter password (will not be echoed):` before
   it reads the password from stdin; `classify` drops that line, so a damaged archive opened
   with the right password stays Corrupt.
5. The first success ends the attempts. When every attempt failed as Password required,
   the archive fails with the count only *(decision)*: "Password required — none of N vault
   passwords worked. Add the right password under Archives · Archive passwords, then use
   Retry failed." (N counts the vault passwords tried; an empty vault and an unreadable one
   have their own sentence.) `Job.attempts` keeps the number of attempts of the last run,
   also for a success; it is checkpointed, the password is not.
6. Pause waits for the whole archive, its attempts included, like any current file. Force
   stop ends the running attempt, removes the folder and requeues the archive; its attempts
   start again on Resume. A crash does the same through the checkpoint.

#### A password that worked

Kept per archive in memory only, `Actor::remembered`, keyed by the archive's path, size
and modified time *(decision)*. An extraction of the same archive again in this app
session tries it first, then the usual order without it: after Force stop or a crash
restore while the app runs, after Edit setup, after a plan error, after a new scan. It is
remembered when an extraction with it succeeds, and already when the listing of an archive
with encrypted headers succeeds with it (that proves it), so a Force stop during that
extraction still finds it. A password removed from the vault is not tried, even when
remembered. It never reaches the checkpoint, the logs, a message or the UI, and an app
restart forgets it: the full order runs again.

#### Password transport: stdin

The password is written to 7-Zip's stdin (`Conversion::start_with_input` for the
extraction, `worker::capture(…, input, …)` for the listing), followed by a line break, and
stdin is then closed. The command line has no `-p` switch then; without a password it has
an explicit empty `-p`, so 7-Zip never waits at a prompt. So the password is not in the
process list, in the logged `args`, or in Windows' process-creation auditing. The
alternative, `-p<password>`, was not needed.

Evidence (7-Zip 26.06 x64, WinRAR 7 `Rar.exe`, generated fixtures): extraction with the
password on stdin exits 0 and writes the files for zip (ZipCrypto and AES-256), 7z, 7z
`-mhe=on`, rar and rar `-hp`; `7z l -slt` with the password on stdin lists 7z `-mhe` and
rar `-hp` archives, and fails with exit code 2 and "Cannot open encrypted archive. Wrong
password?" for a wrong one; a wrong password on stdin fails every format with exit code 2.
Passwords with CJK letters (`女巫 pw-2`, 7z and rar; 7-Zip cannot create a zip with a
non-ASCII password), spaces, a leading or trailing space and `%PATH%` work, with
`-sccUTF-8`. The compressed tar pipe never needs a password: gzip, bzip2 and xz cannot be
encrypted, and both sides keep the empty `-p`. The opt-in tests
`real_7zip_never_waits_for_a_password_and_takes_one_on_stdin` and
`real_7zip_tries_the_vault_passwords_in_order` repeat this.

Remaining exposure: the password is in this app's memory while it runs (vault entries are
read per archive, and the remembered one is kept; the memory is not wiped), in the pipe to
7-Zip, and in plain text in the vault file, as legacy stored it.

#### Secrecy

- `archive::Secret` has a redacting `Debug` (`Secret(***)`, also inside `Vec`, `Option`,
  `Extract` and panic messages) and no `Display` or `Serialize`; only the vault module reads
  its text (`expose` is crate-private).
- Logs record "attempt k of N" and the outcome only: `archive_attempt_failed` (`attempt`,
  `attempts`, `class`, `stage` listing or extraction, `exit_code`), `attempt`/`attempts` on
  `archive_extraction_started` and `archive_extraction_finished`, and `attempts`, `vault`
  (the path), `vault_passwords` (the count) and `vault_error` on
  `archive_extraction_failed`. The GUI logs `archive_vault_changed` with the action and the
  count.
- The UI shows each vault entry as `••••••` and `#n`, the same mask whatever the length
  (legacy showed one dot per character, up to 12). The Add password dialog masks the text
  unless the 👁 toggle shows it; the text is dropped when the dialog closes.
- The opt-in tests grep every file the app wrote (logs, checkpoint, its lock, output,
  workspace) for the fixture passwords, as text and as JSON-escaped text, after real
  extractions; a positive control finds them in the vault file.

#### Retry failed after Start

**Retry failed** now extracts a failed archive again at any time *(decision)*, also after
files were converted or published and after the batch finished:

- Before any file was attempted (`Session::replannable`), round 1's behavior stays: the
  failed archives become Pending, the file jobs are dropped and the whole queue is planned
  again once the archives are done; Ready returns to Ready.
- Later, the failed archives and files become Pending and the batch is Paused; Resume runs
  them. Archive jobs come first in the queue, so a pending archive extracts before the
  remaining files. When it is extracted, `planner::plan_archive` plans only its files and
  `Planned::append` adds them, with their empty folders and skipped system files, at the end
  of the session (`archive_files_appended`). They are converted or copied, then Finalizing
  publishes them like any other staged file. A Finished batch therefore runs the
  extraction, the new files and the finalization of that group; a Paused one continues
  with everything that was pending.
- Why numbering stays correct: every file of an archive lands below `<output>/<folder>/`,
  and that first-level name was reserved at the scan (no source entry and no other
  archive may have it, case-insensitively). Re-organize counts per directory below a
  first-level folder and Rename per first-level folder, and natural order is decided within
  that folder. So the group planned alone gets exactly the names a plan of the whole source
  would give it, and no other job's output or number changes. The planner test
  `an_archive_planned_alone_gets_the_outputs_of_a_whole_plan` checks this for all four
  Re-organize × Rename combinations, and the engine test compares a retried batch with a
  batch where the archive extracted at once.
- The appended group still gets every check a whole plan gets: name collisions inside the
  group, against the outputs and empty folders of the session's other jobs, and against
  what exists in the output now (`paths::check_destination`), including files published
  since the scan. A group that fails these checks fails the archive as Other ("Extracted, but its files could not be added to the queue, so
  they were discarded: …"), removes its folder and changes no other job. An archive without
  files to plan appends nothing.
- The session grows only by appending, so the indexes of running and finished jobs stay
  valid. The checkpoint is saved once the archive is Completed and its files are appended,
  in one save, so a crash never leaves an extracted archive without its files. Pause, Force
  stop, close and restore work on the grown session like on any other; a Force stop or crash
  during the extraction requeues the archive, which then plans its files again.
- A Finished batch with a failed archive keeps its workspace, since Retry failed can still
  use it (`Session::retryable` counts every failed job). Round 1's notice "Edit setup and
  scan again" and its disabled Retry button are gone.

#### No automatic retry

Adding a password changes only the vault file; nothing is extracted until **Retry failed**
*(decision)*. After adding, the section says "Password #3 added. Use Retry failed to try it
on 1 archive that needs a password." when the queue has such archives
(`Session::need_password`).

#### Vault UI

- **🔑 Archive passwords · N** in the Archives card, a collapsible section shown while
  Auto-extract is on, with the count in its title. Unlike the rest of the setup it stays
  editable while a queue exists (like the shutdown setting), because adding a password and
  then Retry failed is the main workflow. The UI holds only the count: it reads the file
  when its path, size or modified time changes, and drops the passwords after counting.
- Each entry is `••••••  #n` with a 🗑 button; removing asks first ("Remove password #2
  from the vault?", **Keep** / **🗑 Remove**). **➕ Add password** opens a dialog with a
  masked field, a 👁 show/hide toggle, **Add** (also Enter) and **Cancel** (also Escape).
  Errors (an unreadable vault, a duplicate, a failed save) appear inline in the section or
  the dialog.
- A failed archive's details show the class and the attempts, e.g. "Password required · 3
  attempts: without a password, then 2 vault passwords", above the message. An archive
  extracted with a vault password says "Extracted with a vault password (attempt 4)". The
  Retry failed tooltip says that failed archives are extracted first, without a password and
  then with each vault password, and that their files join the queue in their own folder.
- Screenshots with temporary data (scratch harness driving the real `ui::App` with
  scripted input): the section, the Add dialog, the hint and the Retry tooltip, and a
  Finished batch after the retry with the archive's files appended.

#### Round 2 tests

- `vault.rs`: the legacy format round-trips and saves like `json.dump`; atomic save leaves
  no temporary file and keeps the old file when the rename cannot happen; creation from the
  example or the skeleton and refusal of a broken template; invalid JSON, wrong shapes,
  non-text entries, a non-UTF-8 file and a folder are reported without the contents; add
  trims, skips duplicates and line breaks; remove refuses when the file changed.
- `archive.rs`: the attempt order (none, vault order, duplicates and unusable entries left
  out, a remembered password first only while in the vault, compressed tars once); only
  Password required retries; the count-only messages; `Secret` redaction in nested
  `Debug`, `Extract` and a panic; the password prompt does not hide a damaged archive.
- `planner.rs`: an archive planned alone gets the outputs, empty folders and skipped files
  of a whole plan in all Re-organize × Rename combinations, without moving earlier jobs;
  collisions with another job's output and with a file in the output now; an empty group;
  only an extracted archive can be planned.
- Engine, with the fake 7-Zip that now knows passwords (encrypted entries or headers):
  the legacy order and stop at the first success, the exact list/extract calls, no `-p`
  beside a password, attempt records and nothing written that contains a password; all
  wrong, an empty vault and an unreadable vault; a damaged archive and a damaged archive
  opened with the right password end the attempts; the remembered password first after Edit
  setup and restore, the full order in a new engine, not after it was removed from the
  vault; Force stop during a password attempt (entries: full order again; headers: the
  proven password first); adding a password retries nothing until Retry failed; retry after
  the batch finished appends only that archive's files with the outputs of a whole plan,
  keeps the earlier jobs, publishes, cleans up and checkpoints the grown queue; a retried
  archive in a paused batch extracts before the remaining files, and Force stop plus
  restore of the grown queue finishes it; an appended group never overwrites a file that
  appeared in the output meanwhile.
- Opt-in, real 7-Zip: `real_7zip_tries_the_vault_passwords_in_order` (zip ZipCrypto and
  AES, 7z, 7z `-mhe`, rar, rar `-hp` with the password second in the vault → attempt 3; a
  CJK password third → attempt 4; a password the vault lacks → Password required after 4
  attempts; a truncated zip → Corrupt after 1; the extracted files published byte for byte;
  the password grep); `real_7zip_retry_failed_after_the_batch_finished_extracts_with_a_new_password`
  (a batch finishes with a header-encrypted 7z failed, the password is added through
  `vault::add`, nothing happens until Retry failed, Resume extracts it into its reserved
  folder with Rename numbering, the earlier outputs are unchanged byte for byte, the
  password grep); the stdin test also lists with the password on stdin.

#### Round 2 limitations

- Listing per attempt runs on the engine thread like round 1's listing; with encrypted
  headers every wrong password is one short listing. Commands wait meanwhile.
- A wrong password for encrypted entries costs an extraction attempt. For 7z, 7-Zip notices
  it only while decompressing ("Data Error in encrypted file"), so with a large archive and
  many vault passwords this can take a while (not measured beyond the small fixtures).
- Passwords are plain text in the vault file and are not wiped from memory.
- Retry failed is only offered in Ready, Paused and Finished, as before; a running batch
  is paused first.
