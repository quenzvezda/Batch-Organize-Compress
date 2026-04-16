"""
session_state.py — Persistent pause-session state for the batch pipeline.

State is written atomically to a JSON file. On app startup the file is
detected and the user is offered the choice to resume or discard the
interrupted batch.

Public API
----------
save_session(state, path)   — atomically write session dict to disk
load_session(path)          — read session dict; None if missing / corrupt
clear_session(path)         — delete session file (idempotent)
session_exists(path)        — True if a session file is present
verify_session(state)       — list of human-readable issue strings; [] = OK
"""

import json
import os
from datetime import datetime


# ── Helpers ──────────────────────────────────────────────────────────────────

def save_session(state: dict, path: str) -> None:
    """Atomically write *state* to *path* as JSON.

    Creates parent directories if they do not exist.
    Writes to a .tmp file first, then renames to avoid partial-write corruption.
    """
    os.makedirs(os.path.dirname(path), exist_ok=True)
    tmp_path = path + ".tmp"
    payload = dict(state)
    payload.setdefault("paused_at", datetime.now().isoformat())
    with open(tmp_path, "w", encoding="utf-8") as f:
        json.dump(payload, f, indent=2, ensure_ascii=False)
    os.replace(tmp_path, path)  # atomic on all major OSes


def load_session(path: str) -> dict | None:
    """Return the session dict from *path*, or None if the file is
    missing or contains invalid JSON."""
    if not os.path.isfile(path):
        return None
    try:
        with open(path, "r", encoding="utf-8") as f:
            return json.load(f)
    except (json.JSONDecodeError, OSError):
        return None


def clear_session(path: str) -> None:
    """Delete the session file.  Safe to call even when the file does not exist."""
    try:
        os.remove(path)
    except FileNotFoundError:
        pass


def session_exists(path: str) -> bool:
    """Return True when a readable session file exists at *path*."""
    return os.path.isfile(path)


def verify_session(state: dict) -> list[str]:
    """Validate that the saved session can be resumed.

    Returns a (possibly empty) list of human-readable issue strings.
    An empty list means the session is ready to resume.
    """
    issues: list[str] = []

    input_folder = state.get("input_folder", "")
    if not os.path.isdir(input_folder):
        issues.append(f"Input folder not found: {input_folder}")

    temp_folder = state.get("temp_folder", "")
    temp_required = (
        state.get("img_success", 0) > 0
        or state.get("vid_success", 0) > 0
        or len(state.get("remaining_images", [])) > 0
        or len(state.get("remaining_videos", [])) > 0
    )
    if temp_required and not os.path.isdir(temp_folder):
        issues.append(f"Temp folder not found: {temp_folder}")

    for img_path in state.get("remaining_images", []):
        if not os.path.isfile(img_path):
            issues.append(f"Missing image file: {os.path.basename(img_path)}")

    for vid_path in state.get("remaining_videos", []):
        if not os.path.isfile(vid_path):
            issues.append(f"Missing video file: {os.path.basename(vid_path)}")

    return issues
