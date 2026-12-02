# Diagnostics and troubleshooting

Use the app's diagnostic logs to inspect a run. Reproduce issues with
disposable inputs and share only the relevant events.

## Temporary-file behavior

Extraction and batch processing have separate batch UUIDs. Resume keeps the
queue's UUID. Each app launch also has a log instance UUID, so a restored
queue's events can be correlated across launches using `batch_id`.

With output `C:\Media\Output`, a new batch stages its files under:

```text
C:\Media\.batch-mover-temp\<batch UUID>\converted\<job UUID>.jpg
```

A copy job (Convert off) stages as `<job UUID>.copy` in the same folder.

Standalone extraction stages each archive in a workspace beside Input. A successful
job publishes the extracted folder beside its archive and moves the original
volumes to Archived originals. For a conversion or copy batch, all attempts finish
before Finalizing publishes each staged file. A one-image batch can pass through staging and finalization too quickly to
notice in Explorer. A paused batch preserves staging. Successful finalization cleans
the workspace; failed batches retain it for retry. Schema-1 restored queues retain
their historical paths. Never infer which executable/session ran from folder timing
alone: use `job_started`, `conversion_staged` and `output_published` events.

## Log location and schema

Use **Open logs** in the GUI. Logs are in a `logs` folder beside the active Rust
checkpoint: `%LOCALAPPDATA%\BatchMover\logs`, for installed copies and development
checkouts alike (`scripts\query-logs.ps1` reads that folder by default). Only when the
one-time copy of an older development checkpoint failed does that launch use
`sessions\logs` of the checkout. The directory is also recorded in `engine_started`.
Logs written under `sessions\logs` by earlier builds stay there; pass `-LogDir` to read them.

Where the files are: each launch logs `app_locations` right after `engine_started`: `root`
(the app folder, only read), `development` (the app folder has a `Cargo.toml`), `data` (the
data folder), `checkpoint`, `settings`, `vault` (the default vault of this launch),
`presets` (the bundled presets folder) and `preset`. The table in
[rust-engine.md](rust-engine.md#data-locations) lists every file the app writes. One-time
copies from former locations follow it: `vault_migrated` (`from` the former default
`config\archive_passwords.json` beside the app, `to` the data folder) and
`checkpoint_migrated` (`from` `sessions\rust-session.json` of a checkout); on failure
`vault_migration_failed` / `checkpoint_migration_failed` (WARN, with `error`), and the former
file is used for that launch. They carry paths only, never the vault's contents. No
`vault_migrated` while `settings_loaded` lists `vault` in `overrides` is expected: a vault
chosen in the settings is never copied. `restored_vault_mapped` (`from`, `to`) means **Restore
queue** loaded a checkpoint that recorded the former default vault and uses the copy in the
data folder instead.

Each line is a JSON object with UTC RFC3339 `timestamp`, monotonic `elapsed_ms`,
ordered `sequence`, `instance_id`, `batch_id`, `job_id`, host `pid`, `app_version`,
`level`, `event` and typed `data`. Files rotate at about 8 MiB and keep their instance
ID across numbered parts. Lines are flushed individually; this is not a guarantee
against power loss. Logs are not automatically deleted by legacy-folder cleanup.

Important events include commands received/applied, checkpoint state and counts,
converter PID/executable/input/staging/output, conversion result, publication,
cleanup result and engine errors.

Responsiveness: `command_received` has `queued_ms`, how long the command waited in the
engine's queue (0 to a few ms normally). When a click seemed to do nothing, compare the
click time with `command_received`: a large `queued_ms` means the engine loop was busy. When
a run stops being active (Paused, Finished, Stopped), `loop_stats` summarizes the engine
loop since the previous one: `ticks`, `tick_mean_ms`, `tick_max_ms`, the longest part of a
tick (`save_max_ms` for the throttled checkpoint and load sample, `collect_max_ms` for
collecting ended jobs, `dispatch_max_ms` for dispatch or finalization), `commands`,
`command_wait_max_ms`, `wakes` (worker wake-ups received; at most one is queued at a time),
`starts` with `start_mean_ms`/`start_max_ms` (time on the engine thread per job start),
`estimate_waits` (dispatch waited for an image header), `yielded` (dispatch or finalization
handed back to the loop for a command), and `probes` with `probe_mean_ms`/`probe_max_ms`
(image header reads on the prober threads; hundreds of milliseconds there mean a busy
disk, which no longer delays commands). Filter with `-Event 'loop_stats' -Json` or
`-Event 'command_*' -Json`. A `tick_max_ms` of several hundred milliseconds with a video is
its encode being synced at the end; with images only it points at the engine thread
waiting for the disk again.

Images are converted inside the app on a worker thread (no Python or other process), so
their `job_started` has `kind` `Image` and null `converter_pid` and `executable`.
`conversion_staged` carries `format` (`jpeg`, or `webp` for an image whose transparency is
kept), `alpha` (true when that transparency is used) and an `image` object: `format`
(the source's container and decoded layout, e.g. `Jpeg/YCbCr`, `Png/Rgba8`, `Jpeg/CMYK`),
`decoder` (`zune` for JPEG, `jpeg-decoder`
for the JPEG layouts zune-jpeg gets wrong, such as components in separate scans,
`image` for PNG, GIF, BMP and WebP, and `heifer` for HEIC/HEIF in builds with the `heic`
feature ([heic.md](heic.md)); see
[image-conversion.md](image-conversion.md#jpeg-decoders-and-layouts)), `extension` (of the
published file: `jpg`, `webp`, or a kept source's `png`/`webp`; `output` already carries
it), `source_width`/`source_height`,
`width`/`height`, `bytes`, `kept_original`, `encoded_bytes`, `exif_bytes`, `huffman_optimized` (false means the standard
Huffman tables were kept; expected never), and the step times `read_ms`, `decode_ms`,
`resize_ms`, `encode_ms` and `write_ms`. A failed image logs `conversion_failed` with the
message in `state` (e.g. `cannot identify image file '…'`, `image file is truncated (…)`,
`unsupported JPEG (arithmetic coding), …`) and no `image` object, except when the
conversion succeeded but its `.webp` (or kept `.png`) name was taken (`Output name
collision: …`, `Output destination already exists …`; see
[image-conversion.md](image-conversion.md#transparency-and-the-webp-output)). Force stop during an image logs
`converter_stop_requested` and `converter_reaped` with a null PID once the current step
ended, then `partial_removed_requeued`. Filter with `-Event 'conversion_*' -Json`; see
[image-conversion.md](image-conversion.md) for the steps and messages. Converter progress output is not dumped on every
frame. Conversion errors include the existing bounded diagnostic tail. Passwords
and credentials must never be added to diagnostic fields: vault passwords go to 7-Zip's
stdin, so the logged 7-Zip arguments never hold one, and archive records carry only
attempt numbers and counts. Paths and filenames are local debugging data; review before
sharing.

Parallel images and checkpoints: every run (Start, Resume, Retry) logs one
`parallel_limit_changed` with `reason` `start` (Auto) or `fixed` and `mode`; in Auto a
later record appears only when the limit changes: `from`, `to`, `reason` (`headroom`,
`other_load` or `memory`), `other_load_percent` (system minus this process, the share of all
logical processors), `system_percent`, `own_percent`, `available_memory_mb`, `cores`, `max`
and `in_flight`. A limit that drops while another program is busy and climbs by one per
second afterwards is the controller working; a limit stuck at 1 with a high
`other_load_percent` means something else keeps the processors busy. `parallel_memory_wait`
(`estimate_mb`, `reserved_mb`, `available_memory_mb`, `in_flight`) means a job waited for
memory; it is logged once per wait. `job_started` carries `in_flight` (counting itself) and
`estimate_mb`. A change of Parallel images while a queue exists logs `parallel_setting_changed`
(`from`, `to`, `state`, `in_flight`); during a run it is followed by `parallel_limit_changed`
with `reason` `setting` (Auto: the limit from the latest load sample). An image's source
check runs on its worker thread, so a source changed since the scan shows up as
`conversion_failed` (`Source changed since planning: …`), not `job_start_failed`; an image
whose output was already published before a crash is logged `conversion_staged` without an
`image` object and completed at finalization, and a Force stop in that moment logs
`published_kept` instead of `partial_removed_requeued`. `workspace_ready` is logged once per run. `checkpoint_saved` has `save_ms`
and `bytes`; during steady progress it appears at most once a second. When a batch
finishes, `checkpoint_stats` summarizes the writes since the app started: `saves`,
`coalesced` (requests that waited for a later write), `total_ms`, `mean_ms`, `max_ms`,
`bytes`, `interval_ms` and `peak_in_flight` of the last run. Filter with
`-Event 'parallel_*' -Json` or `-Event 'checkpoint_stats' -Json`.

Path confirmations emit `path_confirmation_requested` and
`path_confirmation_answered` with a request UUID, the reviewed output and the
accepted boolean. Input errors and output collisions appear as `engine_error`
after the corresponding plan command. Querying logs while the app is writing is
supported: the reader explicitly shares read/write/delete access and tolerates a
partially written final JSON line.

Completion sound emits `sound_requested` (or `sound_disabled`), `sound_started`,
and `sound_finished` / `sound_failed` / `sound_cancelled`. A busy queue produces
`sound_not_queued`. Filter with `-Event 'sound_*' -Json`; playback records carry
the batch ID and their own request ID. A manual Test sound request has no batch ID.

Shutdown emits `shutdown_scheduled` (WARN when the batch had failed jobs; data has
`seconds`, `deadline`, `completed`, `failed` and `record_saved`) or `shutdown_disabled`
after `batch_finished`. A failed schedule is `shutdown_failed`. **Cancel shutdown**
emits `shutdown_cancelled`, `shutdown_not_pending` (exit code 1116) or
`shutdown_cancel_failed`. Setting changes are `shutdown_setting_changed`,
`shutdown_setting_rejected` and `shutdown_setting_clamped`. At startup the
`pending-shutdown.json` record beside the checkpoint produces `shutdown_restored`, or
`shutdown_record_stale` / `shutdown_record_invalid` followed by
`shutdown_record_cleared` with a `reason` (`deadline_passed`, `rebooted`,
`unreadable`, or the cancel outcome). `shutdown_record_failed` means the record could
not be written or removed; `boot_time_unavailable` means the reboot check was skipped.
Filter with `-Event 'shutdown_*' -Json`. The record holds only the batch ID and two
timestamps; it can be inspected directly when a countdown seems wrong.

Video metadata (the recording date, see [video-metadata.md](video-metadata.md)): no tool
is checked at scan time. Before each encode, `metadata_read` records the source's
`container` (`mp4`, `matroska`, `avi`, `mpegts` or `unknown`), `creation_time` (null when the
source has none), `tag` (`format` or `video_stream`), `source` (the box or element it came
from, e.g. `mvhd v0 creation=3706590600`, `Info/DateUTC ns=…`, `IDIT "…"`) and `warning`.
It is INFO, or WARN with `warning` set when the container is unknown or a QuickTime `moov` is
compressed; neither fails the job. `metadata_read_failed` (ERROR, with `problem` and
`error`) means the source could not be read and the video was not encoded. A dated video
then logs `conversion_encoded` (`bytes`: the encode's size before the restore) and, once the
date is written in place, `metadata_restored` with `creation_time`, `tag` (null for jobs
from a build before this field), `boxes` (time boxes written: `mvhd` plus `tkhd` and `mdhd`
per track), `changed` (how many held another value; 0 when a retry finds them done),
`moov_offset` and `ms`, followed by `conversion_staged`. `metadata_restore_failed` (ERROR)
carries `error`, `problem` (`unwritable`, `io` or `damaged`), `creation_time`, `tag`,
`encode_kept`, `step` (`Metadata`, or `Convert` after a damaged encode was discarded) and
`removal_error`. A retry, resume or restart that reuses the kept encode logs
`metadata_retry_restore_only` and no `job_started`, because HandBrake does not run again.
`metadata_encode_missing` (WARN, with `reason`) means the kept encode was missing, empty, not
an MP4 or damaged and the job encodes again. Logs of earlier builds have
`metadata_tool_checked`, `metadata_remux_started`, `metadata_remux_finished`,
`metadata_remux_failed` and `metadata_retry_remux_only` instead. A confirmed **Force stop**
in the GUI is the `stop_requeue` command; `partial_removed_requeued` names the removed
`partial` file and the job `step`. Filter with `-Event 'metadata_*' -Json`.

Convert off (copy-only): each copy logs `job_started` with `kind` `Copy`, `bytes` (the
source size) and null `converter_pid` and `executable`, because no process runs; the copy
is a thread inside the app. Then `conversion_staged`, or `conversion_failed` with the
`state` holding the error (for example "The source changed while it was copied"), or
`job_start_failed` when the source changed before the copy started. A Force stop during a
copy logs `converter_stop_requested` and `converter_reaped` with a null PID, then
`partial_removed_requeued`. Copy progress is not logged; it reaches the GUI only.
`output_published` has `kind` and `keep_modified_time: true` for every copy. After the
files, Finalizing logs one `folder_published` per empty folder (`folder`, `existed`,
and `left`, the folders still to create); a failure to create one is an `engine_error`
from the tick and pauses the batch. A scan with Convert off reads no
recording date. When it left system files out (`desktop.ini`, `Thumbs.db`,
`ehthumbs.db`, `.DS_Store`, any case), it logs `system_files_skipped` with the new batch
ID, `count`, the first 50 `paths` relative to the source, `truncated` and the matched
`names`. Filter with `-Event 'folder_*' -Json` or `-Event 'system_files_*' -Json`.
A scan with Convert on that found animated GIFs or WebPs logs `animated_gifs_copied` (the name predates WebP) with `count`,
the first 50 `paths` and `truncated`: they are copied unchanged instead of converted (see
[GIF conversion](gif-conversion.md)). A scan with Convert on logs `non_media_left_out`
(`count`, the first 50 `paths`, `truncated`, and `types`, e.g. `webp ×20, pdf ×5`) for the
files that are neither images nor videos (system files aside) and shows the same count as a
notice. **Move to Archived originals** in the Input inventory logs
`non_media_move_started` (`input`, `archived`, `files`, and `source`: `scan` from the Input
inventory, `queue` for the files a plan left out) when its thread starts, then
`non_media_archived` when it ends (`archived`, `moved`, the first 50 moved `paths`,
`kept`/`kept_count` for files that stayed in Input, each with its `error`, and `stopped`
when **Stop** ended it early; its files not attempted have the error `Stopped`), at WARN
when any stayed. An archive extracted again after the batch started logs its own record
for its files.

Every `output_published` has `bytes`, the published size (`Job.output_size`, null when it
could not be read), and `batch_finished` sums them up: `measured_files`, `input_bytes` and
`output_bytes` over the completed files whose size was measured (archives aside). The
Finished status shows the same sums, e.g. *1240 files · 18.4 GB → 6.1 GB (67% smaller).*;
a session published before this field existed shows no sizes for its earlier files.

The UI logs `keep_awake` (`on`, and `error` when Windows refused) whenever it starts or
stops holding off system sleep for a running batch.

**Extract archives** checks 7-Zip and logs `archive_tool_checked` (`path`, `formats`,
`error`). After the extraction session exists, `archive_discovered` is logged per
archive (`archive`, `folder`, `extraction`, `format`,
`bytes`, `volumes` counting the first) plus `archive_volume_consumed` for each further
volume. A folder name that would merge with a source entry or another archive logs
`archive_collision_rejected` (`archive`, `folder`, `with`, `with_archive`) before the
`engine_error`. Each extraction logs `archive_extraction_started` (`converter_pid`,
`executable`, `format`, `entries` and `unpacked_bytes` from the listing, `listed` false for
a compressed tar whose listing shows only the inner tar, `free_bytes`, `volumes`, and the
exact `args` and `upstream_args`), then `archive_extraction_finished` (`files`, `bytes`,
`elapsed_ms`) or `archive_extraction_failed` (`class`: `PasswordRequired`, `Corrupt`,
`ToolMissing`, `Stopped` or `Other`; `error`, the message shown in the queue; `exit_code`,
null when the listing or a check failed before extraction or the stall timeout stopped
7-Zip; the last 2000 characters of 7-Zip's output as `stderr_tail`; `partial_removed`).
`archive_space_check_failed` (WARN) has `needed`, `available` and `workspace`.
Force stop and closing use the converter events `converter_stop_requested`,
`converter_reaped`, and `partial_removed_requeued`. Extraction progress is shown
in the GUI. Filter with `-Event 'archive*' -Json`.

Older combined queues can also emit `archives_planned`, `archive_retry_replan`,
`archive_retry_append`, and `archive_files_appended`.

Password attempts: an archive is tried without a password, then with each vault password.
Records give only "attempt k of N": `archive_extraction_started` and
`archive_extraction_finished` have `attempt` and `attempts` (N, the no-password attempt
included); each attempt that fails as Password required logs `archive_attempt_failed`
(`attempt`, `attempts`, `class`, `stage` `listing` or `extraction`, `exit_code`).
`archive_extraction_failed` adds `attempts` (made), `vault` (the vault file's path),
`vault_passwords` (entries read) and `vault_error` (why the vault could not be read, which
names the problem but never quotes the file). The GUI logs `archive_vault_changed`
(`action` `added` or `removed`, `passwords` count, `vault`) when the Archive passwords
section changes the file. To check a vault without opening it, compare `vault_passwords`
with the count in the section title. An extraction that finds archives able to take a password
reads the vault once; when the file exists but cannot be read it logs
`archive_vault_unreadable` (WARN; `vault` path, `error` naming the problem without the
contents, `archives` counting those archives) and shows a notice, and the scan goes on. A
missing vault is an empty one and logs nothing.

Listing an archive's contents in the Input inventory (its row opened, or **List all
archives**) logs one `archive_listed` per archive: `archive`, `attempt` of `attempts` (the
attempt that ended it and all planned, the no-password attempt included; both 0 when 7-Zip
did not run: a compressed tar, a missing first volume, an archive that changed since the
scan), `headers_encrypted`, `remembered` (the password that listed encrypted headers is kept
in memory for that archive's extraction), and either `entries`, `files`, `bytes` (unpacked,
all files), `images` and `videos` with `class` null, or `class` and `error`. Failures are
WARN; `Stopped` (Stop, a new scan, a queue opened or the window closed) is INFO. An archive
answered from the cache logs nothing again, and no record names a password.

With **Keep original modified time** on, `output_published` has
`keep_modified_time: true`. `modified_time_failed` (WARN) means that output was still
published, with its conversion time instead of the source's.

Remembered settings: `settings.json` is always in `%LOCALAPPDATA%\BatchMover` (see
[rust-engine.md](rust-engine.md#remembered-settings)); it holds only paths and choices, no
secrets, and can be opened directly. Each launch logs `settings_loaded` (`path`, `existed`,
`file_version`, `overrides` naming the stored tool, preset and vault overrides,
`missing_overrides` with `setting` and `path` of each one that no longer exists and was
replaced by the default, `window`); it is WARN when an override is missing. A file that
could not be used logs `settings_corrupt` (WARN) first: `error` (what is wrong, e.g. `not
valid: … at line 1 column 40`), `moved_to` (the `.bad` copy) or `move_error`, and `saving`
(false: nothing is saved this launch). With a remembered window, the first frame logs
`settings_window_restored` (`x`, `y`, `width`, `height`, `maximized`, `position_used`,
and `monitors`, the work areas in physical pixels); WARN with `position_used: false` means
the position was off every monitor and Windows placed the window. Every write logs
`settings_saved` (`path`, `bytes`, `reason` `change` or `close`), at most once a second while
something keeps changing; `settings_save_failed` (ERROR, `error`) leaves the previous file
in place. No `settings_saved` after a restore means the restored queue's values were only
shown, not remembered. Filter with `-Event 'settings_*' -Json`.

Conversion tools (see [rust-engine.md](rust-engine.md#conversion-tools-and-first-run-setup)):
the setup window logs `tools_setup_opened` (`reason`: `first_run`, `advanced` or
`not_set_up`), one `tool_status` per check (`tool` `handbrake` or `sevenzip`, `status`
`found`/`missing`/`broken`, `path`, `version`, `source` `override`/`app_managed`/`bundled`/
`system`/`path`, `error`; WARN unless found) and `tools_setup_closed` (`result` `done` or
`skipped`, the status of each tool, `skipped`, `downloading`). A path taken from Locate… or a
download logs `tool_chosen` (`tool`, `path`, `source`); a loaded queue that takes it logs
`tools_changed` (`from`, `to`, `state`).

The HandBrakeCLI download logs `tool_download_started` (`version`, `url`, `from` > 0 when a
partial file is resumed, `total`), `tool_download_progress` at 25, 50 and 75 % (`received`,
`total`, `bytes_per_second`), `tool_download_retry` (WARN: `attempt`, `from`, `error`) when a
connection failed and is resumed, `tool_download_finished` (`bytes`, `seconds`), then
`tool_installed` (`version`, `path`). It ends instead with `tool_download_cancelled`
(`received`; the `.part` file stays for the next try), `tool_hash_mismatch` (ERROR:
`expected`, `actual`, `url`; the file was deleted and nothing ran) or `tool_download_failed`
(ERROR: `error`, which also covers a zip refused for an unsafe path, a staged executable
that does not report the pinned version, and a failed move into place). Filter with
`-Event 'tool*' -Json`.

**Start batch** logs `handbrake_tool_checked` (`path`, `videos`, `version`, `error`)
when the plan needs HandBrakeCLI. A failed check logs `tools_required` (WARN:
`request_id`, `needs` with `tool`, `files`, `path`, `error`) and waits for
`tools_answered` (`answer` `retry`, `continue` or `cancel`). After Continue,
`tool_skipped_at_scan` reports the affected tool and failed job count. **Extract archives**
logs `archive_tool_checked` as described above.

Fonts: each launch writes one `fonts_loaded` record with the Windows font `folder`, the
fallback faces `loaded` (name, file, face index, bytes) and `read_ms`. It is WARN when a
font was `skipped` (file and error) or no font folder was found. Chinese, Japanese or
Korean names drawn as boxes point to a skipped font here.

## Filter instead of dumping entire files

```powershell
# Last 50 records in the most recently written application instance.
.\scripts\query-logs.ps1
# Summarize that instance by event/level.
.\scripts\query-logs.ps1 -Summary
# Only errors, or output lifecycle events.
.\scripts\query-logs.ps1 -Level ERROR -Json
.\scripts\query-logs.ps1 -Event 'output_*' -Json
# A batch across launches, one job, or events after a timestamp.
.\scripts\query-logs.ps1 -BatchId '<UUID>' -Limit 100 -Json
.\scripts\query-logs.ps1 -JobId '<UUID>' -Json
.\scripts\query-logs.ps1 -Since '2026-11-23T22:00:00+07:00' -Json
```

`-LogDir` selects a specific log directory. `-AllInstances` includes older launches.
`-Event` accepts a PowerShell wildcard. Truncated/invalid JSON records are counted
on stderr and skipped. `-Json` keeps stdout as JSONL for further machine filtering.
The script reads records without changing them, defaults to a bounded result count,
and filters before displaying full event details.

After an issue, provide the approximate time and what you clicked. Start diagnosis
with the latest instance summary/errors, identify the batch/job, then query only
that lifecycle. Check whether `output_published` followed `conversion_staged` and
whether `cleanup_finished`, `cleanup_failed`, or an intentional retained workspace
explains the final directories.
