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
  extracted/                         # reserved; Auto-Extract is not ported yet
```

Conversions do not publish directly to their final destinations. Successful jobs
are checkpointed as Staged. After the conversion queue is exhausted, Finalizing
publishes staged files with no-overwrite hard links, checkpoints completion, and
removes their staging links. Recovery recognizes an output/staging pair only when
they are the same filesystem object. A conflicting unrelated output is retained,
and the converted file stays available for retry.

Pause and normal close keep staged data. Stop reaps the active subprocess before
deleting its partial file; completed conversions remain staged. A successful batch
removes its complete owned workspace. A failed batch retains its workspace for retry;
closing/editing the queue or planning a new batch discards the old workspace.
Cleanup failures become visible engine errors. Cleanup does not recursively remove
the shared parent or another session. Version-1 checkpoints keep their old layout
and are cleaned conservatively without recursive deletion of an unmarked tree.

Tests cover staging before finalization, pause/resume persistence, workspace cleanup
including simulated extraction files, refusal of ownership mismatches, preservation
of source/other-batch files, real Pillow conversion, and crash recovery around
publication. Real archive extraction and extraction retry are a later milestone.
