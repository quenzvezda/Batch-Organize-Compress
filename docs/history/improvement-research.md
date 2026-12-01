# Improvement Research: Pause/Resume & Auto-Extract

> **Correction (2026-11-23):** The conclusion below that HandBrakeCLI has no native pause/resume is incorrect. Versioned official source confirms interactive `p`/`r` commands. Windows console control and persistent recovery require separate handling. See [HandBrakeCLI native pause/resume research](handbrake-native-pause-research.md) for the updated findings and remaining integration checks. Treat the older pause analysis below as historical research.

> **Status:** Research-only — no code changes in this document.  
> **Scope:** Two proposed features: (1) Pause/Resume pipeline execution, (2) Auto-Extract archives.  
> **OS Target Assumption:** Windows-primary (app currently uses `CREATE_NO_WINDOW`, `winsound`, `os.startfile`). Cross-platform notes included where relevant.

---

## Table of Contents

1. [Feature 1: Pause/Resume](#feature-1-pauseresume)
   - [Area 1: Image Conversion Pause/Resume](#area-1--image-conversion-pauseresume)
   - [Area 2: Video Conversion (HandBrakeCLI) Pause/Resume](#area-2--video-conversion-handbrakecli-pauseresume)
   - [Area 3: Resume-After-App-Close (Persistent State)](#area-3--resume-after-app-close-persistent-state)
   - [Risk Assessment](#risk-assessment)
2. [Feature 2: Auto-Extract Archives](#feature-2-auto-extract-archives)
3. [Recommendation Summary](#recommendation-summary)

---

## Feature 1: Pause/Resume

### Area 1 — Image Conversion Pause/Resume

#### Current Architecture

`batch_convert_images()` in `src/convert.py` processes images **sequentially** — one file at a time in a `for` loop on a single background thread. There is no concurrency, no thread pool, no async batching.

```python
for i, input_path in enumerate(image_files, start=1):
    # convert one image, update progress, repeat
```

#### Pause Strategy for Images

Because processing is strictly sequential, pausing is trivially safe:

1. Add a `threading.Event` flag (e.g. `_pause_event`) on the `App` class.
2. **At the top of each loop iteration** (before converting the current file), call `_pause_event.wait()` — if the flag is clear (paused), this blocks the loop until the user resumes.
3. The currently-in-progress image (already in Pillow's `img.save()`) finishes naturally — there is no interrupt mid-file.

**Pseudocode:**
```python
for i, input_path in enumerate(image_files):
    pause_event.wait()      # blocks if paused; instant if running
    convert_image(...)
    progress_callback(i / total)
```

**State minimum to save:**
- Index of last completed image (or equivalently, list of files not yet processed).
- `output_folder`, `quality`, `max_resolution` — already read upfront.

**Race condition analysis:** None. The loop is single-threaded. `threading.Event` is thread-safe.  
**Recommendation:** ✅ Safe and simple. Implement as described above.

---

### Area 2 — Video Conversion (HandBrakeCLI) Pause/Resume

#### A. Does HandBrakeCLI Support Native Pause/Resume?

**Conclusion: NO.**

HandBrakeCLI has no CLI flags (`--pause`, `--resume`, `--checkpoint`) or internal queue management. The GUI's pause button manages the queue in the GUI process itself; HandBrakeCLI is an independent subprocess that has no knowledge of the GUI queue state.

*Evidence:*
- HandBrakeCLI documentation lists no pause/resume flags.
- HandBrake GitHub forum threads confirm: "CLI does not support pause/resume natively."
- The GUI pause feature is implemented in the GUI layer (job queue held in memory), not in the encoding engine.

#### B. File Corruption Risk Matrix

| Scenario | Output File State | Resumable? | Action Required |
|---|---|---|---|
| **Graceful finish** (encoding completes normally) | Valid, finalized MP4 | N/A — already done | None |
| **OS Suspend** (`NtSuspendProcess` on Windows) **then Resume** | Valid — process is frozen in RAM, no writes incomplete | ✅ Yes, encoding continues as if nothing happened | Resume process handle |
| **OS Suspend → App Closes** (process is orphaned) | Partial/invalid MP4 — OS eventually terminates the orphaned process | ❌ No — file header not written | Delete partial output; re-encode from scratch |
| **Force Kill** (`process.kill()`) mid-encode | Corrupt — MP4 container index not written | ❌ No — ffmpeg/HandBrake cannot resume partial encodes | Delete partial output; re-encode from scratch |
| **Process Kill + Re-start** (graceful option) | Input untouched; old partial output deleted | ✅ Yes — but must re-encode full video from 0% | Delete partial; re-queue the video |

**Key finding:** HandBrake does **not** write a temp file then rename. It writes directly to the output path. A killed process leaves a partial MP4 with no `moov` atom (the index) → virtually unplayable and cannot be remuxed reliably with ffmpeg.

#### C. Safe Pause Strategy (Windows)

**Option A: OS-Level Process Suspend via `NtSuspendProcess`**

Windows exposes `NtSuspendProcess` and `NtResumeProcess` through `ntdll.dll`. These freeze **all threads** in the target process.

```python
import ctypes

ntdll = ctypes.WinDLL('ntdll')

def suspend_process(pid: int):
    PROCESS_ALL_ACCESS = 0x1F0FFF
    handle = ctypes.windll.kernel32.OpenProcess(PROCESS_ALL_ACCESS, False, pid)
    if not handle:
        raise RuntimeError(f"Cannot open process {pid}")
    ntdll.NtSuspendProcess(handle)
    ctypes.windll.kernel32.CloseHandle(handle)

def resume_process(pid: int):
    PROCESS_ALL_ACCESS = 0x1F0FFF
    handle = ctypes.windll.kernel32.OpenProcess(PROCESS_ALL_ACCESS, False, pid)
    if not handle:
        raise RuntimeError(f"Cannot open process {pid}")
    ntdll.NtResumeProcess(handle)
    ctypes.windll.kernel32.CloseHandle(handle)
```

**⚠️ Critical Risk: Pipe Deadlock**

The current code reads HandBrakeCLI's stdout **synchronously** character-by-character:
```python
for char in iter(lambda: process.stdout.read(1), ""):
    ...
```

If the parent is **blocked on `process.stdout.read(1)`** when `NtSuspendProcess` is called:
- The child can no longer write to the pipe.
- The parent's read call blocks indefinitely waiting for data.
- **Result: deadlock — the app hangs.**

**Deadlock Mitigation Required:**  
The stdout reading loop must move to a **separate thread** before pause is implemented. The read thread drains stdout into a queue; the main conversion thread processes from the queue. When pausing:
1. Signal the conversion thread to pause (via `threading.Event`).
2. Wait for the conversion thread to reach a safe "between-characters" point where it is not blocked on the queue.
3. Call `suspend_process(pid)`.

This is non-trivial to implement correctly.

**Option B: Graceful Pause (Finish Current Video)**

Let the current video encoding complete, then hold the queue before starting the next video.

- Implementation: Same `threading.Event` approach as images.
- User presses Pause → flag is set.
- After current video finishes, before starting the next, `pause_event.wait()` blocks.
- User presses Resume → flag is cleared, next video starts.

**Trade-offs:**
- A long video (e.g. 10-minute 4K file) may take several more minutes before the pause actually takes effect.
- Zero risk of file corruption.
- Much simpler to implement.
- No OS-level hacks required.

**Option C: Kill + Re-queue**

Kill the current HandBrakeCLI process, delete the partial output, save the current video's path as "pending" in the session state.

- On Resume: the video is re-encoded from 0%.
- Wastes all encoding time already spent on the current video.
- Safe for file integrity (partial output is deleted).

#### D. OS Differences

| Platform | Mechanism | Notes |
|---|---|---|
| **Windows** | `NtSuspendProcess` / `NtResumeProcess` via `ntdll.dll` + ctypes | Works on child processes. Requires `PROCESS_ALL_ACCESS` handle. Risk: pipe deadlock (see above). |
| **macOS / Linux** | `os.kill(pid, signal.SIGSTOP)` / `os.kill(pid, signal.SIGCONT)` | Clean, POSIX-standard. Same pipe deadlock risk if reading synchronously. |

Since the app is **Windows-only**, only the `ntdll` path is needed. No unified cross-platform implementation is required.

#### E. Recommendation for Video Pause

**Recommended: Option B (Graceful Pause)**

Rationale:
- Zero corruption risk.
- No pipe deadlock possible.
- Minimal code complexity.
- Most users accept that a long video will finish before the pause is visible — this is the same behavior as HandBrake GUI's "Pause after this job."

If sub-video-granularity pause is absolutely required in a future iteration, a proof-of-concept must be built first to validate the thread-safety of the pipe-suspend interaction before it is shipped.

---

### Area 3 — Resume-After-App-Close (Persistent State)

#### State Schema

A JSON file at `{project_root}/session/batch_state.json` should store the following:

```json
{
  "schema_version": 1,
  "run_id": "2026-04-15_21-00-00",
  "status": "paused",
  "started_at": "2026-04-15T21:00:00",
  "paused_at": "2026-04-15T21:15:03",

  "config": {
    "input_folder": "E:\\Batch Rename - Mover\\input",
    "output_folder": "E:\\Batch Rename - Mover\\output",
    "temp_folder": "E:\\Batch Rename - Mover\\temp",
    "quality": 80,
    "resolution": [2000, 2000],
    "preset_file": "E:\\...\\NVENC 1080p30 35Q.json",
    "do_convert": true,
    "do_reorganize": true,
    "do_rename": true
  },

  "phases": {
    "images": {
      "status": "done",
      "total": 120,
      "completed": 120,
      "failed": 3,
      "failed_files": ["path/to/bad.png"]
    },
    "videos": {
      "status": "paused",
      "total": 69,
      "completed": 40,
      "failed": 7,
      "failed_files": [],
      "pending": ["path/to/video_41.mp4", "..."],
      "in_progress": "path/to/video_41.mp4"
    },
    "reorganize": { "status": "pending" },
    "rename": { "status": "pending" }
  },

  "integrity": {
    "input_folder_mtime": 1713202503.0,
    "temp_folder_mtime": 1713202700.0,
    "input_file_count": 189
  }
}
```

**Fields explanation:**
- `status`: `running | paused | completed | failed`
- `phases[x].status`: `pending | running | paused | done | failed`
- `phases.videos.in_progress`: path of the video that was mid-encode when paused/killed (must be re-encoded from 0% on resume)
- `integrity.*`: snapshot at pause time; compared at resume time to detect folder changes

#### Atomic Write Strategy

Naive `json.dump(f, data)` is **not crash-safe**. Use write-then-rename:

```python
import json, os, tempfile

def save_state_atomic(state: dict, state_file: str):
    dir_path = os.path.dirname(state_file)
    with tempfile.NamedTemporaryFile('w', dir=dir_path, suffix='.tmp',
                                    delete=False, encoding='utf-8') as tf:
        json.dump(state, tf, indent=2, ensure_ascii=False)
        tf.flush()
        os.fsync(tf.fileno())
        tmp_path = tf.name
    os.replace(tmp_path, state_file)   # atomic on Windows (Python 3.3+)
```

Also maintain a `.bak` copy: before each write, copy current `batch_state.json` → `batch_state.json.bak`. On load failure, try `.bak`.

#### Verification Step Before Resume

When the user launches the app and a `batch_state.json` exists with `status = "paused"`:

```
1. Load batch_state.json
   └─ If corrupt → try .bak → if both fail → discard, show "No resumable session"

2. Verify config paths:
   a. input_folder still exists?
      └─ No → FAIL: "Input folder was moved or deleted"
   b. temp_folder still exists?
      └─ No → FAIL: "Temp folder not found — cannot resume"
   c. output_folder still exists?
      └─ No → create it (safe)
   d. preset_file still exists? (if do_convert=true)
      └─ No → FAIL: "Preset file missing"

3. Verify integrity:
   a. input_folder mtime matches snapshot?
      └─ Changed → WARN: "Input folder was modified since pause. Resume may produce inconsistent results."
   b. input_folder file count matches snapshot?
      └─ Different → same WARNING (user can choose to continue or abort)
   c. temp_folder mtime matches snapshot?
      └─ Changed → WARN: "Temp folder was modified. Resume may skip already-converted files."

4. Handle in-progress video:
   a. If phases.videos.in_progress is set:
      └─ Delete partial output file (if exists) in temp_folder
      └─ Move in_progress path back to pending[0]

5. Show resume dialog to user:
   "Found a paused batch from {run_id}. X/Y images done, P/Q videos done. Resume?"
   [Resume] [Discard & Start Fresh]
```

#### Edge Cases

| Edge Case | Handling |
|---|---|
| State file corrupt, backup also corrupt | Discard both; show "No resumable session found" |
| Input folder deleted | Hard fail — cannot resume without source files |
| Temp folder deleted | Hard fail — all converted-so-far work is lost; must restart |
| Some files added to input folder since pause | Warn user; those new files will not be in the pending list (they will be missed unless user restarts) |
| Some files deleted from input folder since pause | Graceful skip — when the pending path doesn't exist, log as failed and continue |
| App crashes mid-encode (no pause signal) | `in_progress` field has the last video; on resume it is treated as `pending` (re-encode from 0%) |
| User closes app during image convert | Last image may be partially written to temp — detect by checking if output file size < threshold, or simply re-convert it (idempotent for images: overwrite is safe) |
| State saved, then user manually deletes temp folder | Verification Step detects temp missing → fail clearly |

---

### Risk Assessment

| Area | Risk Level | Notes |
|---|---|---|
| Image Pause/Resume | 🟢 **Low** | Simple event flag on a sequential loop. No PoC needed. |
| Video Graceful Pause (finish current job) | 🟢 **Low** | Same event flag approach. Only UX concern is wait time. |
| Video OS-Level Suspend (`NtSuspendProcess`) | 🔴 **High** | Pipe deadlock is a real crash risk. Requires stdout-to-queue refactor + PoC to validate. **Do not ship without PoC.** |
| Persistent State JSON | 🟡 **Medium** | Atomic write is well-understood. Main complexity is the verification step and edge cases. |
| Resume-After-App-Close (full flow) | 🟡 **Medium** | Requires careful integration with the UI (resume dialog), state update on every video completion, and cleanup on success. |

**Recommended implementation order:**
1. Implement graceful Pause/Resume for images + videos (low-risk, high UX value).
2. Add session state persistence with atomic JSON write.
3. Implement the resume dialog and verification step.
4. **Only if needed:** prototype OS-level suspend in a throwaway script, validate no deadlock, then integrate.

---

## Feature 2: Auto-Extract Archives

### Overview

When the input folder contains `.zip`, `.rar`, `.7z` (and optionally `.tar`, `.gz`, `.tar.gz`) files, the app should automatically extract them into the temp folder before the convert/organize pipeline runs. The goal is "Extract to folder" behavior — each archive extracts into a subfolder named after the archive filename (without extension).

### Pipeline Integration Point

```
[Input folder scan]
     ↓
[Step 0 (new): Auto-extract archives → temp/]
     ↓
[Step 1: Convert (if enabled)]
     ↓
[Step 2: Reorganize (if enabled)]
     ↓
[Step 3: Rename (if enabled)]
     ↓
[Move temp/ → output/]
```

Non-archive files in the input folder are handled by the existing copy/convert step unchanged.

### Library Recommendations

| Library | Formats | Password | Pure Python | External Dependency |
|---|---|---|---|---|
| `zipfile` (stdlib) | ZIP | ✅ (bytes) | ✅ | None |
| `py7zr` | 7z | ✅ | ✅ | None |
| `rarfile` | RAR (v4, v5) | ✅ | ✅ (mostly) | `unrar` or `bsdtar` binary |
| `patool` | ZIP, RAR, 7z, tar, gz, bz2, etc. | ✅ (limited) | ❌ | Various CLI tools |

**Recommended stack:**
- `zipfile` for `.zip` (stdlib, no install needed)
- `py7zr` for `.7z` (pure Python, pip install)
- `rarfile` for `.rar` (pip install; requires `unrar.exe` on Windows — include in project or require user to install)
- Optionally `patool` as catch-all for `.tar`, `.gz`, `.tar.xz` etc.

### Password Try-All Logic

```python
def try_extract(archive_path, output_dir, passwords: list[str]) -> bool:
    """
    Tries extracting the archive without password first,
    then with each password in order.
    Returns True on success, False if all attempts fail.
    """
    for password in [None] + passwords:
        try:
            _extract(archive_path, output_dir, password)
            return True
        except (BadPasswordError, WrongPasswordError, RuntimeError):
            continue
    return False
```

Each library has a different exception type for wrong password:
- `zipfile`: `RuntimeError: Bad password for file`
- `py7zr`: `py7zr.exceptions.PasswordRequired` or `py7zr.exceptions.Bad7zFile`
- `rarfile`: `rarfile.BadRarName` or `rarfile.RarWrongPassword`

The try-all loop catches these and moves on to the next password.

### Password Storage UI

A dedicated "Password Vault" panel in the app settings. Passwords are stored in a plain JSON file at `{project_root}/config/archive_passwords.json`:

```json
{
  "passwords": ["password123", "cosplay2024", "secret"]
}
```

The UI would have:
- A small list widget showing stored passwords (masked or visible toggle).
- Add / Remove buttons.
- A "Test" button to try against a selected archive.

**Security note:** Passwords are stored in plain text. This is appropriate for a local single-user desktop tool where the passwords are for media archives (not credentials). No encryption is required unless the user requests it.

### Failed Extraction Reporting

If all passwords fail for an archive:
1. Log: `[ERROR] Failed to extract {archive_name}: all {n} passwords attempted, none succeeded.`
2. GUI: Show a warning label or badge near the progress section: `⚠️ 2 archives failed to extract`.
3. The batch continues (failed archives are skipped, not fatal to the pipeline).

### Edge Cases

| Case | Handling |
|---|---|
| Archive has no password | Try `None` first (no password); succeeds immediately |
| Archive is corrupt | Log as failed; skip |
| Archive contains another archive (nested) | Out of scope for v1 — extract outer, inner archive remains in temp as-is |
| Extracted folder already exists in temp | Use `exist_ok=True` / merge, or overwrite |
| Archive has same name as a regular folder in input | The archive folder takes precedence in temp; regular folder is handled separately |
| `.rar` multipart archives (`.part1.rar`, `.part2.rar`) | `rarfile` handles multipart automatically if all parts are present; log if parts missing |
| `unrar` binary not found | Detect at startup; disable RAR extraction with informative warning in UI |

### Recommended Implementation Plan (High Level)

1. Add `src/extract.py` with `auto_extract_archives(input_folder, temp_folder, passwords)`.
2. Add `config/archive_passwords.json` (default: empty list).
3. Add password vault UI panel (collapsible or separate tab).
4. Insert Step 0 in `_process_files()` before the convert step.
5. Collect extraction results; show summary with failed count.
6. Add `unrar` detection at app startup; show warning if missing.

---

## Recommendation Summary

| Feature | Feasibility | Complexity | Recommended Approach | Prerequisite PoC? |
|---|---|---|---|---|
| Image Pause/Resume | ✅ High | 🟢 Low | `threading.Event` at loop top | No |
| Video Graceful Pause | ✅ High | 🟢 Low | `threading.Event` between videos | No |
| Video Mid-Encode Suspend | ⚠️ Medium | 🔴 High | `NtSuspendProcess` + async stdout | **Yes — required** |
| Session State / Resume-After-Close | ✅ High | 🟡 Medium | Atomic JSON + verification step | No |
| Auto-Extract (no password) | ✅ High | 🟢 Low | `zipfile` + `py7zr` + `rarfile` | No |
| Auto-Extract (password vault) | ✅ High | 🟡 Medium | Try-all loop + JSON config + UI panel | No |

**Bottom line:**  
- Pause/Resume for images and graceful-pause for videos is straightforward and safe to implement now.  
- Mid-encode video suspend is architecturally risky (pipe deadlock) and needs a proof-of-concept before any production integration.  
- Auto-extract is well-supported by available Python libraries and can be implemented incrementally (no-password first, then password vault).
