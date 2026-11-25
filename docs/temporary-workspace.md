# Temporary data lifecycle

## Python inspection

The old Python implementation has separate shared `temp` and `temp_extract`
folders. `src/main.py` explicitly attempts removal of `temp_extract` in `finally`
when the batch is not paused, but catches every cleanup exception and ignores it.
The normal output path removes `temp` after moving results; this removal is not a
general finally cleanup for conversion errors. `src/convert.py` opens Pillow images
without an explicit context-manager close. These are code-level cleanup weaknesses,
not a reproduced diagnosis of the user's historical leftover-folder incident.
Paused batches intentionally keep extraction sources for resume.

## Rust changes

Each new session has a UUID workspace beside the output folder, on the same volume:

```text
.batch-mover-temp/<session UUID>/
  owner.json
  converted/<job UUID>.jpg, .mp4, or .copy for a copy-only batch
  extracted/<archive job UUID>/      # one folder per archive, Auto-extract only
```

With Auto-extract, every archive of the source root is extracted into its own folder under
`extracted` before the queue is planned; the files are converted or copied from there like
source files. Force stop and a crash leave a partial folder that is removed before that
archive is extracted again; a failed archive's folder is removed at once. Only job folders
belong in `extracted`: anything else found there after an extraction is removed and fails
that archive. Edit setup and a plan error after extraction remove the extracted data with
the workspace.

Conversions do not publish directly to their final destinations. Successful jobs
are checkpointed as Staged. After the conversion queue is exhausted, Finalizing
publishes staged files with no-overwrite hard links, checkpoints completion, and
removes their staging links. Recovery recognizes an output/staging pair only when
they are the same filesystem object. A conflicting unrelated output is retained,
and the converted file stays available for retry.

Pause and normal close keep staged data. Stop reaps the active subprocess before
deleting its partial file; completed conversions remain staged. A successful batch
removes its complete owned workspace. A failed batch retains its workspace while Retry
failed can still run something (a failed archive of a started batch cannot be extracted
again, so on its own it keeps nothing);
closing/editing the queue or planning a new batch discards the old workspace.
Cleanup failures become visible engine errors. Cleanup does not recursively remove
the shared parent or another session. Version-1 checkpoints keep their old layout
and are cleaned conservatively without recursive deletion of an unmarked tree.

Tests cover staging before finalization, pause/resume persistence, workspace cleanup
including simulated extraction files, refusal of ownership mismatches, preservation
of source/other-batch files, real Pillow conversion, and crash recovery around
publication. Archive extraction, its partial folders, retry and the post-extraction checks
are covered by the milestone 6 tests in [porting-milestones.md](porting-milestones.md).
