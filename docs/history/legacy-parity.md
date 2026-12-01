# Legacy behavior and migration order

This is a behavior comparison, not a claim of feature parity. Source of truth for
the old flow: `src/main.py` (extract, convert or copy, reorganize, rename, finalize),
`src/move.py`, `src/rename.py`, `src/extract.py`, and `src/convert_video.py`.

## First milestone: folder and operation semantics

Implemented for new Rust sessions: Re-organize preserves first-level parents and
flattens children within each parent; Rename uses a per-parent counter. The earlier
global flatten/`Media 000001` implementation has been replaced. Convert Off
(copy-only) is ported as well (milestone 5). All eight Convert × Re-organize × Rename
combinations are checked against the original Python modules
(`convert_reorganize_rename_matrix_matches_the_legacy_modules` in
`tests-rust/pipeline.rs`), including mixed images/videos, non-media files, empty
folders, Unicode names, root-level files and a failed job. The behavior and the
deliberate divergences are in
[porting-milestones.md](porting-milestones.md#5-convert-off-copy-only--done).

For an input root containing `Album A/Chapter 1/photo.png` and
`Album B/Chapter 2/photo.png`, the old app behaves as follows after conversion:

| Re-organize | Rename | Behavior |
| --- | --- | --- |
| Off | Off | Preserve `Album A/Chapter 1/photo.jpg` and `Album B/Chapter 2/photo.jpg` |
| On | Off | Preserve the Album parents, flatten their children within each Album, naming outputs from relative child paths and per-directory indexes, e.g. `Album A/Chapter 1_1.jpg` |
| Off | On | Rename only files directly within each first-level Album. Files still inside Chapter subfolders are untouched by rename |
| On | On | Flatten within each Album, then natural-sort intermediate names and rename to `Album A/Album A 1.jpg`, etc.; numbering restarts for each Album |

Additional legacy details to lock down with fixtures:

- Files directly under the selected input root are not touched by Re-organize or
  Rename; conversion still changes the media format. Selecting an Album itself as
  input changes which folders count as parents. Do not silently change this rule.
- Re-organize uses each file's relative containing directory, replacing separators
  with underscores, and a counter that restarts for each source directory.
  Direct files inside an Album get an intermediate `._1.ext` style name.
- Rename numbers direct files per first-level parent in natural filename order
  (natsort's default key: numbers by value, whitespace and case significant).
  Image and video extensions share that parent's counter.
- Convert Off copies all input files before organization/renaming, including
  non-media files, which then share the Re-organize and Rename counters. Empty
  folders are copied too; Re-organize keeps only empty first-level folders. It is not
  a no-op and does not require HandBrake, ffprobe or ffmpeg. Done, with a
  deliberate divergence: the system files `desktop.ini`, `Thumbs.db`, `ehthumbs.db` and
  `.DS_Store` are skipped and take no counter number; a folder left with only them is
  created empty. File attributes are not copied, and a source with only empty folders
  is refused.
- Fixtures for all eight Convert/Re-organize/Rename combinations cover root-only
  media, multiple parents, deep children, Unicode names, natural number ordering,
  mixed media, non-media files, empty folders, failed jobs and name collisions. Done.
- Preserve output planning before work begins. Rust's no-overwrite behavior is an
  intentional protection: do not port the old finalization that deletes existing
  output files/directories automatically.

## Subsequent milestones

The current, ordered port plan with sub-milestones is in
[porting-milestones.md](porting-milestones.md). The list below is the original outline.

1. Port the folder rules and independent Convert/Re-organize/Rename options, with
   the fixture matrix above and end-to-end output-tree comparisons.
2. Add completion events and sound options. Default to one batch notification;
   make per-job sound optional. Do not trigger sound on every GUI repaint, pause,
   restored finished session, or merely submitted control command.
3. Port archive extraction and its password/retry flow. Rust should own staging,
   queue and subprocesses; expose CLI paths for `7z.exe` and `UnRAR.exe` (and assess
   `WinRAR.exe` as an alternative). Python remained a Pillow conversion worker until
   images moved into Rust (see [image-conversion.md](../image-conversion.md)); Python is no
   longer needed at runtime.
   Validate those settings through actual extraction jobs, not inactive fields.
   Done (milestone 6). Round 1: 7-Zip alone handles every format including RAR5, so UnRAR
   is not used; 7-Zip is validated by extracting a test archive at scan time. Extracted
   folders are first-level parents as in legacy, checked against the legacy modules for
   all eight Convert × Re-organize × Rename combinations. Deliberate divergences: a folder
   name that would merge is refused, archives outside the source root are copied rather
   than dropped in Convert Off, and volume sets are one archive. Round 2: the legacy vault
   file and its order (none, then each password), passwords passed on 7-Zip's stdin, and
   Retry failed for archives also after Start. Details in
   [porting-milestones.md](porting-milestones.md#6-auto-extract-archives-and-password-vault--done).
4. Complete video runtime verification, progress/ETA, metadata restoration, and
   Windows native HandBrake pause transport. Keep persistent recovery separate
   from pausing a live encoder.
5. Add remaining operational options: open input/output folders, readable run logs,
   sound repeat count and shutdown delay/cancellation. Shutdown should be tied to
   the intended batch result, not a generic cleanup path.

UI direction: retain the clearer queue/status layout, but bring back the old
compact operation group and familiar names. Labels must reflect implemented
behavior: Re-organize cannot merely be a relabeled global Flatten option.

## Small navigation fix delivered separately

Browse now initializes at the field's existing directory, or its file's parent.
For a destination that does not exist yet, it starts at the nearest existing
ancestor instead of an unrelated Windows default folder. Folder and executable
pickers use the same rule.
