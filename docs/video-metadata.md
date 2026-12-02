# Video recording date (`creation_time`)

HandBrakeCLI 1.8.1 has no metadata passthrough: every encode carries the encode time as
`creation_time`, at format level and on each stream. The app therefore reads the date from
the untouched source before encoding and writes it into the staged MP4 afterwards. Both
steps run inside the app (`src/metadata.rs` with `metadata/iso.rs`, `mkv.rs`,
`avi.rs`, `asf.rs` and `time.rs`); no external tool is involved. Until this change ffprobe read the
source and an ffmpeg remux wrote a second staging file (milestone 3 in
[porting-milestones.md](history/porting-milestones.md#3-restore-video-creation_time-metadata--done)).
The engine flow, retry and logging are described there and in
[debugging.md](debugging.md).

## Where each container keeps the date

The reader reproduces what ffprobe printed for the engine's former call
(`-select_streams v:0 -show_entries format_tags=creation_time:stream_tags=creation_time`).
The container is recognized by its first bytes, not by the extension.

| Container | Format level | First video stream | Notes |
| --- | --- | --- | --- |
| MP4, MOV, M4V, 3GP (ISO BMFF, QuickTime) | `mvhd` creation time | `mdhd` creation time of the first track whose handler is `vide` (`tkhd` is not shown) | Seconds since 1904; version 0 boxes hold 32 bits, version 1 boxes 64 bits. An mdta key `creation_time` in `moov/meta` or `udta/meta` (or a track's) replaces the binary value and is printed as written. |
| MKV, WebM (Matroska) | Segment Info `DateUTC` (nanoseconds since 2001-01-01) | A SimpleTag `creation_time` that targets the video track's UID | A global SimpleTag `creation_time` (any case, its key keeps its case) replaces `DateUTC`. The header is read up to the first Cluster, then the Info, Tracks and Tags elements the SeekHead points to, as FFmpeg does. |
| AVI | `IDIT` chunk, or tag 0x13 of a Nikon `ncdt/nctg` list | none | `Mon Mar 10 15:04:43 2003` becomes `2003-03-10 15:04:43` (no zone); `YYYY/MM/DD…` is copied verbatim with dashes, a trailing `\n` included. `ICRD` is `date`, not `creation_time`. |
| WMV (ASF) | Creation Date of the File Properties Object (FILETIME, 100 ns since 1601-01-01 UTC) | none | Read by the ASF specification, not by ffprobe parity: 0 or a set Broadcast flag means no date. Kept in whole seconds (`2024-05-06T07:08:09.000000Z`), as MP4 holds no more. |
| MPEG-TS, M2TS, MTS | none | none | The same first bytes also decide whether a `.ts` file is a video at all (`metadata::is_mpeg_ts`): TypeScript source is not media. |
| Anything else (MPEG-PS `mpg`/`mpeg`, FLV) | none | none | Logged as a warning (`metadata_read` at WARN); the video still converts, without a date to restore. |

ffprobe's rules for the binary MP4 values, all reproduced:

- A raw value of 0 means no tag.
- A raw value below 2 082 844 800 (the 1904 offset) is read as Unix time, a workaround of
  FFmpeg for buggy muxers.
- A value that does not fit microseconds, or that the Windows CRT `gmtime` of FFmpeg's
  mingw builds rejects (before 1970, after 3000-12-31), gives no tag.
- Printed as `%Y-%m-%dT%H:%M:%S.%06dZ`, e.g. `2021-06-15T08:30:00.000000Z`.
- Apple's `com.apple.quicktime.creationdate` is a different tag; it was never used and still
  is not (legacy parity). iPhone videos have the date in `mvhd`/`mdhd` as well.

The engine keeps the format value first, then the first video stream's; a blank value counts
as none. The value is stored in `Job.creation_time` as printed, where it was found in
`Job.creation_tag` (`format` or `video_stream`, for the log).

**Sources are read the way FFmpeg tolerates them:** a child box larger than its parent is
cut at the parent's end, a box smaller than its header ends the list, a time box that is too
short is skipped, and a Matroska or AVI file cut off in its header gives what was read up to
there. A file without `moov` cannot be read (ffprobe failed on it too), so the job fails
before encoding: the app cannot tell whether the output would lose a date. A compressed
QuickTime `moov` (`cmov`) is not read; it counts as untagged with a warning.

## Writing the date into the encode

`metadata::restore` (`iso::patch`) overwrites the creation and the modification time of
`mvhd`, of every `tkhd` and of every `mdhd` with the value T, in seconds since 1904. That is
what FFmpeg's MP4 muxer wrote for `-metadata creation_time=…`, so ffprobe and Explorer read
the same as after the former remux.

- **In place.** Only the existing 32- or 64-bit fields change; the size and every other
  byte stay as HandBrake wrote them, and `moov` keeps its position. A web-optimized encode
  (`moov` before `mdat`) stays web-optimized, a `moov`-last encode stays `moov`-last. 64-bit
  `mdat` sizes are fine.
- **Checks before the first byte is written:** the file starts with `ftyp`; its top-level
  boxes cover it exactly (a cut-off `mdat` or `moov` fails); there is exactly one `moov` and
  at least one `mdat`; every box inside `moov` is well formed (no tolerance here); `mvhd`
  exists; no mdta `creation_time` key would hide the value; the value fits: a version 0 box
  cannot hold a date after 2040-02-06 06:28:15 UTC, and a date before 1970 would read back as
  Unix time, so both are refused.
- **The value is parsed like ffmpeg's `av_parse_time`:** `YYYY-MM-DD[T| ]HH:MM:SS`, an
  optional fraction (truncated), then `Z`, `±HH`, `±HHMM` or `±HH:MM`. Without a zone it is
  local time, as for ffmpeg (AVI `IDIT` and Nikon values). Trailing text, such as the `\n`
  of a verbatim `IDIT`, is an error; ffmpeg then wrote no date either.
- **Then** the file is flushed, every field is read back, and the reader must find T at
  format level and on the video stream (`metadata::carries`, compared to the second).
- **Idempotent.** Writing the same value again changes nothing, so a crash in the middle of
  a patch is repaired by running it again.
- It takes milliseconds (7–9 ms per video in the end-to-end run below, including the read
  back), so it runs on the engine thread. No process starts; Pause and Force stop have
  nothing to wait for.

## Failures

`metadata::Error` carries a `Problem` that decides what the engine keeps:

| Problem | Examples | Job | Retry failed |
| --- | --- | --- | --- |
| Source unreadable (any problem while reading the source) | no `moov`, file in use, broken Matroska header | Fails before encoding | Reads the source again |
| `unwritable` | not a date ffmpeg accepts, before 1970, after 2040 in 32-bit boxes, hidden by an mdta key, read back differently | Fails; encode kept, step `Metadata` | Only the restore |
| `io` | the encode is open in another program, disk error | Fails; encode kept, step `Metadata` | Only the restore |
| `damaged` | the encode is cut off, has no `moov`, broken boxes | Fails; encode discarded, step `Convert` | Encodes again |

A job whose source had a date is never published without it. Before each restore-only run
the kept encode is read: missing, empty, not an MP4 or damaged means a full encode
(`metadata_encode_missing`); unreadable (`io`) fails the job again and keeps the encode.

## Differences from the former ffmpeg remux

Measured on 22 HandBrake 1.8.1 encodes (research prototype; `NVEC-28.json` with and without
web optimization, sources in MP4, MOV, MKV, WebM and AVI): format and every stream level
identical to the remux, decoding clean, Explorer *Media created* identical. What differs:

- HandBrake's own tags stay: `encoder` remains `HandBrake 1.8.1 2024062200` and the brands
  `mp42`/`mp42iso2mp41` (the remux wrote `Lavf…` and `isom`/`isomiso2mp41`).
- No Nero `chpl` box is added, the chapter text track is not rebuilt and `udta/meta/ilst` is
  untouched; the patch changes 8 (or 16) bytes per time box and nothing else. The remux
  changed the file size; the patch never does.
- A date after 2040-02-06 is refused (the job fails, the encode is kept) instead of being
  wrapped into the 32-bit field. HandBrake 1.8.1 writes version 0 boxes.
- The preset's `Optimize`/`Mp4HttpOptimize` is no longer read: the patch never moves `moov`.
- A file that is no video at all but has a video extension: ffprobe failed on it, so the job
  failed before encoding; now it reads as an unknown container (warning) and HandBrake fails
  the job.

## Verification

- Unit tests in `src/metadata.rs` build every fixture byte by byte, so they need no
  tool: MP4 version 0 and 1, raw value rules, mdta override and refusal, an audio track
  before the video track, 64-bit `mdat`, `moov` first and last, a cut-off file, trailing
  bytes, two `moov`, an oversized child (refused in an encode, cut in a source), 2040+ and
  pre-1970 refusal, unparsable values, an idempotent second patch, Matroska `DateUTC` and
  `creation_time` tags (global, on the video track, after the clusters through the
  SeekHead), AVI `IDIT` in both forms and Nikon dates, MPEG-TS and unknown files.
  `metadata/time.rs` and `metadata/avi.rs` test the time rules and `IDIT` parsing.
- `date_reader_matches_ffprobe` (opt-in, in `tests/pipeline.rs`) compares the reader
  with ffprobe, called exactly as the engine used to, on every video below a folder: format
  value, stream value and the chosen value with its level must be equal, or both must refuse
  the file. Read-only. On the research folder (37 generated fixtures, real HandBrake
  encodes, patched and remuxed copies, cut-off files) 133 of 133 files read alike; with the
  fixtures of earlier milestones 151 of 151; the four videos in the checkout's `input` too.
  To check phone videos:

  ```powershell
  $env:BATCH_MOVER_DATE_PARITY_DIR = 'D:\Phone videos'
  cargo test --test pipeline -- --ignored date_reader_matches_ffprobe --nocapture
  ```

  It needs ffprobe on PATH (or its path in `FFPROBE`); the app does not.
- The opt-in `real_handbrake_*` tests encode a generated clip with the real HandBrakeCLI and
  check the published output with the reader and, when installed, with ffprobe: the date at
  format and stream level, the size and `moov` offset HandBrake wrote, `moov` last with the
  bundled preset and first with a web-optimized copy of it, HandBrake's `encoder` tag kept.
- End-to-end (scratch harness running the real `ui::App` with a temporary `LOCALAPPDATA`):
  five sources, an MP4 with format and stream tags, an MP4 with only a stream tag, an MKV
  with `DateUTC`, an AVI with `IDIT 2003-03-10 15:04:43` (local, UTC+7) and an MP4 dated 2050.
  ffprobe read the published outputs as `2021-06-15T08:30:00.000000Z` (three) and
  `2003-03-10T08:04:43.000000Z` on format, video and audio streams, Explorer's
  `System.Media.DateEncoded` the same instants; the 2050 video failed with "after
  2040-02-06 and does not fit the 32-bit mvhd box" and its encode was kept.

## Known limitations

- Only the value forms listed above are written. `av_parse_time` also takes compact dates
  (`20210615T083000`), a time without a date and `now`; none is produced by the reader for
  binary dates, but a free-text Matroska tag or mdta key in such a form fails the job (encode
  kept), where ffmpeg would have written it.
- Sources with a compressed `moov` read as untagged.
- A version 0 encode cannot carry a date after 2040-02-06.
