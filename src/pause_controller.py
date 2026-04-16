"""Thread-safe pause/force-stop/resume controller for the batch conversion pipeline."""
import threading
import os


class PauseController:
    """
    Controls graceful and force-stop pause/resume for the batch pipeline.

    Two pause modes:
      - Graceful: background thread blocks at the next check_and_wait() call
        (after the current file finishes).
      - Force-stop: kills the active HandBrakeCLI subprocess immediately; the
        current video is re-queued so it re-converts on resume.

    Typical call flow:
      Background thread       │  GUI thread
      ──────────────────────  │  ───────────────────────────────
      check_and_wait() → ...  │  request_pause()
      check_and_wait() blocks │                 → on_paused cb fires
                              │  resume()       → on_resumed cb fires
      check_and_wait() returns│
      batch continues         │
    """

    def __init__(self):
        self._run_event = threading.Event()
        self._run_event.set()          # starts as "running"
        self._stop_event = threading.Event()
        self._paused_notified = False  # guard: fire on_paused exactly once per pause cycle

        # Active encoding process tracking (for force-stop)
        self._process = None
        self._current_input: str | None = None
        self._current_output: str | None = None

        # Input path of the force-killed video; persists until reset()
        self.forced_video: str | None = None

        # GUI callbacks — set by main.py; called via self.after(0, ...) wrappers
        self.on_paused = None    # fired when thread first enters paused state
        self.on_resumed = None   # fired from GUI thread inside resume()

    # ── State queries ────────────────────────────────────────────────

    @property
    def is_stop_requested(self) -> bool:
        return self._stop_event.is_set()

    @property
    def is_paused(self) -> bool:
        return not self._run_event.is_set()

    @property
    def is_pause_requested(self) -> bool:
        return not self._run_event.is_set() and not self._stop_event.is_set()

    # ── Background-thread API ────────────────────────────────────────

    def check_and_wait(self) -> bool:
        """
        Checkpoint for batch loops — call at the top of each iteration.

        Returns True  → stop was requested; caller should break the loop.
        Returns False → either running normally or was paused and just resumed.
        Blocks        → when paused gracefully; unblocks on resume() or force-stop.
        """
        if self._stop_event.is_set():
            return True
        if not self._run_event.is_set():
            if not self._paused_notified:
                self._paused_notified = True
                if self.on_paused:
                    self.on_paused()
            self._run_event.wait()
        return self._stop_event.is_set()

    def register_video(self, process, input_path: str, output_path: str):
        """Track the active HandBrakeCLI subprocess so force-stop can kill it."""
        self._process = process
        self._current_input = input_path
        self._current_output = output_path

    def unregister_video(self):
        """Clear subprocess tracking after encoding finishes (normally or via error)."""
        self._process = None
        self._current_input = None
        self._current_output = None
        # forced_video intentionally NOT cleared here; persists until reset()

    def pause_pipeline(self):
        """
        Called by _process_files after a force-stop causes a batch function to
        return early with remaining files.  Blocks until resume() is called.
        Fires on_paused if it hasn't fired yet this cycle.
        """
        if not self._paused_notified:
            self._paused_notified = True
            if self.on_paused:
                self.on_paused()
        self._stop_event.clear()
        self._run_event.clear()
        self._run_event.wait()
        self._paused_notified = False

    # ── GUI-thread API ───────────────────────────────────────────────

    def request_pause(self):
        """Graceful pause: block background thread at next check_and_wait()."""
        self._run_event.clear()

    def request_force_stop(self):
        """
        Force-stop: kill the active subprocess immediately.

        * Records forced_video so _process_files can re-queue it.
        * Deletes the partial output file.
        * Sets stop_event so check_and_wait() returns True on the next call.
        * Sets run_event to unblock any thread waiting at check_and_wait().
        """
        self.forced_video = self._current_input
        proc = self._process
        if proc is not None:
            try:
                proc.terminate()
            except Exception:
                pass
        if self._current_output and os.path.exists(self._current_output):
            try:
                os.remove(self._current_output)
            except OSError:
                pass
        self._stop_event.set()
        self._run_event.set()   # unblock any thread waiting at _run_event.wait()

    def resume(self):
        """
        Resume after graceful pause or force-stop.
        Fires on_resumed (from GUI thread), then unblocks the background thread.
        """
        self._paused_notified = False
        self._stop_event.clear()
        if self.on_resumed:
            self.on_resumed()
        self._run_event.set()

    def reset(self):
        """Reset all state before starting a fresh batch."""
        self._process = None
        self._current_input = None
        self._current_output = None
        self.forced_video = None
        self._paused_notified = False
        self._stop_event.clear()
        self._run_event.set()
