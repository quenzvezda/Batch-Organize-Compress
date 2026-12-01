# Pause / Resume Session Persistence

## Overview

When the user pauses a batch (gracefully or via Force Stop), the application
saves a **session state file** to `sessions/session.json` inside the project
root.  On the next app launch, if this file exists, the user is offered the
choice to **resume** or **discard** the interrupted batch.

---

## Session State File

| Location | `<project_root>/sessions/session.json` |
|----------|---------------------------------------|
| Format | JSON, UTF-8 |
| Write strategy | Atomic — written to `session.json.tmp` first, then `os.replace()` |

The `sessions/` directory is listed in `.gitignore` and is never committed.

### Schema

```json
{
  "version": 1,
  "run_id": "2026-04-16_12-00-00",
  "paused_at": "2026-04-16T12:30:00.123456",

  "input_folder": "E:\\...",
  "output_folder": "E:\\...",
  "temp_folder": "E:\\...\\temp",
  "preset_file": "E:\\...\\config\\preset.json",

  "quality": 85,
  "resolution": [2000, 2000],
  "do_convert": true,
  "do_reorganize": true,
  "do_rename": true,
  "play_sound": true,
  "sound_repeat": 1,
  "do_shutdown": false,
  "shutdown_delay_minutes": 1,

  "remaining_images": ["E:\\...\\img1.jpg", "E:\\...\\img2.png"],
  "remaining_videos": ["E:\\...\\video.mp4"],

  "img_success": 10,
  "img_failed": 0,
  "vid_success": 3,
  "vid_failed": 1,
  "image_count": 20,
  "video_count": 10,
  "input_convert_size": 1234567890
}
```

---

## Lifecycle

```
App start
  └─ sessions/session.json exists?
       ├─ NO  → normal start
       └─ YES → show "Resume Paused Batch?" dialog
                 ├─ User clicks NO  → clear session file + delete temp folder → normal start
                 └─ User clicks YES → verify_session()
                                       ├─ issues found → show error → discard → normal start
                                       └─ OK → restore GUI config → launch _process_files(resume_session=state)

During batch
  └─ Pause triggered (graceful or force-stop)
       └─ PauseController.on_paused fires → save_session() → enter paused UI

Batch completes / errors
  └─ finally block: clear_session() (only if not still paused)
```

---

## Verification Before Resume (`verify_session`)

Before resuming, `verify_session(state)` checks:

1. `input_folder` path still exists on disk
2. `temp_folder` path still exists (contains partially converted output)
3. Every path in `remaining_images` is a real file
4. Every path in `remaining_videos` is a real file

If any check fails, the session is discarded and the user is informed.

---

## Resume Behaviour

- GUI fields (input/output folders, quality, preset, checkboxes, etc.) are
  **restored from the session** rather than read from the current widget state.
- The `temp/` folder is **not wiped** — previously converted files are kept so
  that only the remaining files are re-processed.
- Cumulative success/fail counts from the interrupted run are carried forward.
- Progress bar starts from `0` within the resumed slice but the overall
  position reflects already-completed work.

---

## Module: `src/session_state.py`

| Function | Signature | Description |
|----------|-----------|-------------|
| `save_session` | `(state: dict, path: str) -> None` | Atomically write state JSON |
| `load_session` | `(path: str) -> dict \| None` | Load state; `None` if missing/corrupt |
| `clear_session` | `(path: str) -> None` | Delete file (idempotent) |
| `session_exists` | `(path: str) -> bool` | True if file present |
| `verify_session` | `(state: dict) -> list[str]` | Validate; empty = OK |
