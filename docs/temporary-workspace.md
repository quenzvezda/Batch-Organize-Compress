# Temporary workspaces and recovery

A new queue gets a UUID-named workspace under `.batch-mover-temp`. The workspace has an ownership marker and lives beside the folder where its staged data will be published.

| Queue | Workspace location | Staged data |
| --- | --- | --- |
| Extract archives | Beside Input | One folder per archive under `extracted/`, with receipts for in-progress archive moves |
| Convert or copy | Beside Output | One file per job under `converted/` |

## Archive extraction

The engine verifies staged extraction data before publishing it beside the archive in Input. It records a receipt before publishing the extracted folder or moving original volumes to Archived originals. A restored queue can use the receipt to finish an interrupted move. An archive with a partial extraction and no receipt is extracted again when retried.

## Batch processing

Jobs write to staging first. Finalizing publishes each successful file through a same-volume hard link, checkpoints completion, and removes the staging link. On recovery, the engine recognizes a previously published file only if it is the same filesystem object as the staged file. If a different file already uses that path, it is preserved and the staged result is kept for retry.

## Cleanup

Pause and normal close keep recoverable work. Force stop ends active work and removes partial files that can safely be recreated. Success removes the owned workspace. A failed queue retains the data it needs for retry. When a queue is discarded, cleanup checks the ownership marker before removing its workspace. Version-1 checkpoints retain their original staging paths and use conservative cleanup.

See [Diagnostics and troubleshooting](debugging.md) for the events recorded during staging, finalization, and cleanup.
