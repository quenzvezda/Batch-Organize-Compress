# Auto-Extract Archives

> **Legacy Python app only.** This page describes `src/extract.py`, `src/password_vault.py`
> and `src/main.py`. The Rust app extracts with 7-Zip into the batch workspace and plans
> afterwards. It reads and writes the same vault format (`{"passwords": [...]}`) and tries
> passwords in the same order (none, then the vault in list order), passing them on 7-Zip's
> stdin. Its vault defaults to `%LOCALAPPDATA%\BatchMover\archive_passwords.json` (copied
> once from its own `config\archive_passwords.json` when that exists) and can point at this
> app's file to share it. Its behavior, the verified 7-Zip results and the divergences from
> this page are in
> [porting-milestones.md](porting-milestones.md#6-auto-extract-archives-and-password-vault--done)
> and [rust-engine.md](rust-engine.md#auto-extract-archives).

## Overview

When the input folder contains archive files (`.zip`, `.7z`, `.rar`, `.tar` and
variants), the Auto-Extract feature automatically extracts them into a staging
area before the rest of the pipeline runs.  Each archive is extracted into its
own subfolder inside `temp_extract/`, named after the archive (without
extension).  The staged files then flow through the normal convert → reorganize
→ rename pipeline exactly as if they had been placed in the input folder
directly.

This is useful when:
- You receive batches of images or videos as compressed archives.
- Archives are password-protected and you want a single managed password list.
- You want a fully automated, hands-off workflow from compressed input to
  organized/renamed output.

---

## Supported Formats

| Extension | Library | Password support | Notes |
|---|---|---|---|
| `.zip` | `zipfile` (stdlib) | ✅ | No external dependency |
| `.7z` | `py7zr` | ✅ | Pure Python; `pip install py7zr` |
| `.rar` | Native UnRAR CLI | ✅ | Requires `unrar` binary; the app checks `%LOCALAPPDATA%\UnRAR`, `bin\UnRAR.exe`, and PATH |
| `.tar` | `tarfile` (stdlib) | ❌ | No external dependency |
| `.tar.gz` / `.tgz` | `tarfile` (stdlib) | ❌ | No external dependency |
| `.tar.bz2` | `tarfile` (stdlib) | ❌ | No external dependency |
| `.tar.xz` | `tarfile` (stdlib) | ❌ | No external dependency |

---

## Password Vault

### Configuration

The tracked template lives at `config/archive_passwords.example.json`. The runtime password vault is `config/archive_passwords.json`:

```json
{
  "passwords": ["password123", "cosplay2024", "secret"]
}
```

Passwords are stored in plain text.  This is appropriate for a local
single-user desktop tool where the passwords protect media archives rather than
credentials.

### Managing Passwords in the UI

Enable **Auto-Extract** in the main window to reveal the password vault panel.
The panel provides:

- A list of all stored passwords.
- **Add** — type a new password and press Add (or Enter).
- **Remove** — select a password in the list and press Remove.

Changes are saved immediately to `config/archive_passwords.json`. If the runtime file is missing, the app creates it automatically from `config/archive_passwords.example.json` or an empty skeleton.

### Extraction Logic

For each archive found in the input folder, extraction is attempted in order:

1. No password (unencrypted).
2. Each password in the vault, in list order.

The first attempt that succeeds completes the extraction.  If every attempt
fails (wrong password or corrupt archive), the archive is skipped and a warning
is recorded.

### Failed Extractions

If all passwords fail for an archive:

- The failure is logged to the console:
  ```
  [ERROR] Failed to extract archive.zip — all 3 passwords attempted, none succeeded.
  ```
- A **warning badge** appears in the UI next to the progress section:
  ```
  ⚠ 2 archive(s) failed to extract
  ```
- The batch **continues** — failed archives are skipped but do not stop the
  pipeline.

---

## Pipeline Flow

```
Input Folder
  │
  ├─ [Auto-Extract]  → extract.py → temp_extract/<archive-name>/
  │                    (runs only when Auto-Extract is enabled)
  │
  ├─ [Convert]       → convert.py / convert_video.py → temp/
  │                    (staged files from temp_extract/ are included)
  │
  ├─ [Reorganize]    → move.py → flatten subfolders in temp/
  │
  ├─ [Rename]        → rename.py → rename files in temp/
  │
  └─ Move temp/ → Output Folder → Delete temp/
```

Non-archive files in the input folder bypass the extract step and enter the
convert step directly, unchanged.

---

## Pause / Resume

The `temp_extract/` staging folder is **persistent** across pause/resume
cycles:

- If the batch is paused during archive extraction, the remaining archive queue
  is saved and extraction resumes from the last completed archive.
- If the batch is paused after extraction has completed, resuming skips the
  extract phase and continues from the convert step — staged files are already
  present.
- If `temp_extract/` is found to be missing at resume time, the extract phase
  runs again from scratch before the pipeline proceeds.
- The session state stored in `sessions/session.json` records whether the
  extract phase has completed, so the app knows at resume time whether staging
  needs to be repeated.

---

## UnRAR Installation

### Why is UnRAR needed?

The Python `rarfile` library is a wrapper around the native `unrar` command-line tool.
It does **not** contain the extraction logic itself — it calls the external `unrar`
binary. Therefore, to extract `.rar` files, you must install the `unrar` binary
separately on your system.

**Other formats** (`zip`, `7z`, `tar*`) use pure Python libraries and do not require
external binaries.

### Automatic Setup

The unified `install.bat` script handles UnRAR installation automatically:

```batch
install.bat
```

This script:
1. Checks if `unrar` is already available on `PATH`
2. If not found, copies `UnRAR.exe` from `bin/` to `%LOCALAPPDATA%\UnRAR`
3. Adds the folder to your User `PATH` environment variable
4. Verifies the installation

**Idempotent:** Safe to run multiple times — already-installed dependencies are skipped.

After running, you may need to **restart your terminal or the application** for the `PATH` change to take effect.

### Detection at Runtime

At startup, `extract.py` calls `check_rar_available()` to verify that the
`unrar` binary is reachable. It first checks `%LOCALAPPDATA%\UnRAR`, then the
bundled `bin\UnRAR.exe`, and finally PATH. RAR extraction itself uses the
native `unrar` CLI so encrypted headers and password-protected archives behave
the same way they do in WinRAR.

| Outcome | Behaviour |
|---|---|
| `unrar` found | RAR extraction is enabled ✅ |
| `unrar` not found | RAR files are skipped; a warning badge appears in the UI ⚠ |

**The warning does NOT block the app or other archive formats** — the batch continues with ZIP, 7z, and TAR files as normal.

---

## Configuration

### New Files

| File | Format | Description |
|---|---|---|
| `config/archive_passwords.json` | JSON | Password vault; read and written by `password_vault.py` |

### `config/archive_passwords.json` Schema

```json
{
  "passwords": []
}
```

| Field | Type | Description |
|---|---|---|
| `passwords` | `array[string]` | Ordered list of passwords to try during extraction |

### New Dependencies (`requirements.txt`)

| Package | Purpose |
|---|---|
| `py7zr` | 7z archive extraction |
| `rarfile` | RAR archive extraction |

---

## Module Reference

### `src/extract.py`

Handles archive discovery, password-retry extraction, and staging.

| Symbol | Kind | Description |
|---|---|---|
| `ARCHIVE_EXTENSIONS` | constant | Tuple of supported archive extensions (e.g. `(".zip", ".7z", ...)`) |
| `ExtractionResult` | dataclass | Holds per-archive outcome plus any paused `remaining_archives` queue |
| `check_rar_available()` | function | Returns `True` if the native UnRAR CLI is reachable in the local install path, bundled bin folder, or PATH; `False` otherwise |
| `try_extract_archive(path, dest, passwords)` | function | Attempts extraction with each password in turn; returns `ExtractionResult` |
| `auto_extract_archives(input_folder, staging_dir, passwords, pause_controller=None, archive_paths=None, remaining_tracker=None)` | function | Scans `input_folder` or resumes from `archive_paths`, extracts each archive into `staging_dir/<name>/`, and persists the remaining queue during pauses |

### `src/password_vault.py`

Atomic read/write of the JSON password store.

| Symbol | Kind | Description |
|---|---|---|
| `load_passwords(config_path)` | function | Reads `config_path`; returns `list[str]`; returns `[]` if file missing or corrupt |
| `save_passwords(passwords, config_path)` | function | Atomically writes `{"passwords": [...]}` to `config_path` via a `.tmp` rename |
