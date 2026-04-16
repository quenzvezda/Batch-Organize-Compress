import os
import time
import winsound
import shutil
import threading
import json
import customtkinter as ctk
from datetime import datetime
from tkinter import filedialog, messagebox
from move import reorganize_files
from rename import rename_files
from convert import batch_convert_images, IMAGE_EXTENSIONS
from convert_video import batch_convert_videos, VIDEO_EXTENSIONS
from file_utils import build_conversion_summary, collect_files, format_size, get_total_size
from console import print_header, print_step, print_success, print_error, print_summary, setup_run_log
from pause_controller import PauseController
from session_state import save_session, load_session, clear_session, session_exists, verify_session

# Set CustomTkinter theme
ctk.set_appearance_mode("System")  # Modes: "System" (standard), "Dark", "Light"
ctk.set_default_color_theme("blue")  # Themes: "blue" (standard), "green", "dark-blue"


class App(ctk.CTk):
    def __init__(self):
        super().__init__()
        self.title("Batch Rename and Converter")
        # Set window size and prevent resizing for cleaner look
        self.geometry("700x650")
        self.resizable(False, False)

        # Paths
        self.current_dir = os.path.dirname(os.path.abspath(__file__))
        self.parent_dir = os.path.dirname(self.current_dir)
        self.input_folder_path = os.path.join(self.parent_dir, "input")
        self.output_folder_path = os.path.join(self.parent_dir, "output")
        os.makedirs(self.input_folder_path, exist_ok=True)
        os.makedirs(self.output_folder_path, exist_ok=True)

        # Session persistence
        _sessions_dir = os.path.join(self.parent_dir, "sessions")
        os.makedirs(_sessions_dir, exist_ok=True)
        self._session_path = os.path.join(_sessions_dir, "session.json")

        # Variables
        self.reorganize_var = ctk.IntVar(value=1)
        self.rename_var = ctk.IntVar(value=1)
        self.convert_var = ctk.IntVar(value=1)
        self.play_sound_var = ctk.IntVar(value=1)
        self.shutdown_var = ctk.IntVar(value=0)

        # Batch state machine: idle | running | pausing | paused
        self._batch_state = "idle"
        self.pause_controller: PauseController | None = None

        # Build UI
        self._build_header()
        self._build_folder_frame()
        self._build_checkbox_frame()
        self._build_settings_frame()
        self._build_options_frame()
        self._build_action_buttons()
        self._build_progress_frame()

        # Collected list of all widgets to disable during processing
        self._lockable_widgets: list = [
            self.input_folder_entry, self.output_folder_entry, self.preset_file_entry,
            self._browse_input_btn, self._browse_output_btn, self._browse_preset_btn,
            self.reorganize_check, self.rename_check, self.convert_check,
            self.quality_entry, self.resolution_x_entry, self.resolution_y_entry,
            self.play_sound_check, self.sound_repeat_entry,
            self.shutdown_check, self.shutdown_delay_entry,
        ]

        # Check for a saved pause session after the window is ready
        self.after(100, self._check_for_saved_session)

    # ── UI Construction ──────────────────────────────────────────────

    def _build_header(self):
        header = ctk.CTkLabel(self, text="Batch Rename & Converter", font=ctk.CTkFont(size=24, weight="bold"))
        header.pack(pady=(20, 10))

    def _build_folder_frame(self):
        frame = ctk.CTkFrame(self)
        frame.pack(padx=20, pady=10, fill="x")

        # Input folder
        ctk.CTkLabel(frame, text="Input Folder:").grid(row=0, column=0, padx=10, pady=10, sticky="w")
        self.input_folder_entry = ctk.CTkEntry(frame, width=350)
        self.input_folder_entry.grid(row=0, column=1, padx=10, pady=10)
        self.input_folder_entry.insert(0, self.input_folder_path)
        self._browse_input_btn = ctk.CTkButton(frame, text="Browse", width=80, command=self._browse_input_folder)
        self._browse_input_btn.grid(row=0, column=2, padx=(0, 5))
        ctk.CTkButton(frame, text="Open", width=60, fg_color="gray", hover_color="dim gray",
                      command=lambda: self._explore_folder(self.input_folder_entry.get())).grid(row=0, column=3, padx=(0, 10))

        # Output folder
        ctk.CTkLabel(frame, text="Output Folder:").grid(row=1, column=0, padx=10, pady=10, sticky="w")
        self.output_folder_entry = ctk.CTkEntry(frame, width=350)
        self.output_folder_entry.grid(row=1, column=1, padx=10, pady=10)
        self.output_folder_entry.insert(0, self.output_folder_path)
        self._browse_output_btn = ctk.CTkButton(frame, text="Browse", width=80, command=self._browse_output_folder)
        self._browse_output_btn.grid(row=1, column=2, padx=(0, 5))
        ctk.CTkButton(frame, text="Open", width=60, fg_color="gray", hover_color="dim gray",
                      command=lambda: self._explore_folder(self.output_folder_entry.get())).grid(row=1, column=3, padx=(0, 10))

        # Preset file
        ctk.CTkLabel(frame, text="Preset File:").grid(row=2, column=0, padx=10, pady=10, sticky="w")
        self.preset_file_entry = ctk.CTkEntry(frame, width=350)
        self.preset_file_entry.grid(row=2, column=1, padx=10, pady=10)
        self.preset_file_entry.insert(0, os.path.join(self.parent_dir, "config", "NVENC 1080p30 35Q.json"))
        self._browse_preset_btn = ctk.CTkButton(frame, text="Browse", width=80, command=self._browse_preset_file)
        self._browse_preset_btn.grid(row=2, column=2, padx=(0, 5))

    def _build_checkbox_frame(self):
        frame = ctk.CTkFrame(self, fg_color="transparent")
        frame.pack(padx=20, pady=5, fill="x")

        self.reorganize_check = ctk.CTkCheckBox(frame, text="Re-organize", variable=self.reorganize_var)
        self.reorganize_check.pack(side="left", padx=(10, 20))
        self.rename_check = ctk.CTkCheckBox(frame, text="Rename", variable=self.rename_var)
        self.rename_check.pack(side="left", padx=20)
        self.convert_check = ctk.CTkCheckBox(frame, text="Convert", variable=self.convert_var)
        self.convert_check.pack(side="left", padx=20)

    def _build_settings_frame(self):
        frame = ctk.CTkFrame(self)
        frame.pack(padx=20, pady=10, fill="x")

        # Quality
        ctk.CTkLabel(frame, text="Quality (0-100):").grid(row=0, column=0, padx=10, pady=10, sticky="w")
        self.quality_entry = ctk.CTkEntry(frame, width=60)
        self.quality_entry.grid(row=0, column=1, padx=10, pady=10, sticky="w")
        self.quality_entry.insert(0, "80")

        # Resolution
        ctk.CTkLabel(frame, text="Resolution:").grid(row=0, column=2, padx=10, pady=10, sticky="w")
        self.resolution_x_entry = ctk.CTkEntry(frame, width=60)
        self.resolution_x_entry.grid(row=0, column=3, padx=5, pady=10)
        self.resolution_x_entry.insert(0, "2000")

        ctk.CTkLabel(frame, text="x").grid(row=0, column=4, padx=5, pady=10)

        self.resolution_y_entry = ctk.CTkEntry(frame, width=60)
        self.resolution_y_entry.grid(row=0, column=5, padx=5, pady=10)
        self.resolution_y_entry.insert(0, "2000")

    def _build_options_frame(self):
        frame = ctk.CTkFrame(self, fg_color="transparent")
        frame.pack(padx=20, pady=5, fill="x")

        # Sound
        self.play_sound_check = ctk.CTkCheckBox(frame, text="Play Sound", variable=self.play_sound_var)
        self.play_sound_check.grid(row=0, column=0, padx=10, pady=5, sticky="w")
        self.sound_repeat_entry = ctk.CTkEntry(frame, width=40)
        self.sound_repeat_entry.grid(row=0, column=1, padx=5, pady=5)
        self.sound_repeat_entry.insert(0, "1")
        ctk.CTkLabel(frame, text="Times").grid(row=0, column=2, padx=5, pady=5, sticky="w")

        # Shutdown
        self.shutdown_check = ctk.CTkCheckBox(frame, text="Shutdown When Finish", variable=self.shutdown_var)
        self.shutdown_check.grid(row=0, column=3, padx=(30, 10), pady=5, sticky="w")
        self.shutdown_delay_entry = ctk.CTkEntry(frame, width=40)
        self.shutdown_delay_entry.grid(row=0, column=4, padx=5, pady=5)
        self.shutdown_delay_entry.insert(0, "1")
        ctk.CTkLabel(frame, text="Min Delay").grid(row=0, column=5, padx=5, pady=5, sticky="w")

    def _build_action_buttons(self):
        frame = ctk.CTkFrame(self, fg_color="transparent")
        frame.pack(padx=20, pady=(15, 5), fill="x")
        frame.columnconfigure(0, weight=1)

        self.start_processing_button = ctk.CTkButton(
            frame, text="START PROCESSING",
            font=ctk.CTkFont(size=14, weight="bold"),
            height=40, command=self._on_start_or_resume
        )
        self.start_processing_button.grid(row=0, column=0, sticky="ew", padx=(0, 5))
        # Store defaults for resetting later
        self._start_btn_default_fg = self.start_processing_button.cget("fg_color")
        self._start_btn_default_hover = self.start_processing_button.cget("hover_color")
        self._start_btn_default_text = "START PROCESSING"

        self._pause_btn = ctk.CTkButton(
            frame, text="⏸ Pause",
            font=ctk.CTkFont(size=13, weight="bold"),
            height=40, width=110,
            fg_color="#F59E0B", hover_color="#D97706",
            command=self._on_pause_click,
        )
        self._pause_btn.grid(row=0, column=1, padx=5)
        self._pause_btn.grid_remove()

        self._force_stop_btn = ctk.CTkButton(
            frame, text="⚡ Force Stop",
            font=ctk.CTkFont(size=12, weight="bold"),
            height=40, width=120,
            fg_color="#EF4444", hover_color="#DC2626",
            command=self._on_force_pause_click,
        )
        self._force_stop_btn.grid(row=0, column=2, padx=5)
        self._force_stop_btn.grid_remove()

        self.open_logs_button = ctk.CTkButton(
            frame, text="Open Logs",
            font=ctk.CTkFont(size=12),
            height=40, width=100, fg_color="gray", hover_color="dim gray",
            command=self._open_logs,
        )
        self.open_logs_button.grid(row=0, column=3)

        self.cancel_shutdown_button = ctk.CTkButton(
            self, text="Cancel Shutdown",
            fg_color="#D32F2F", hover_color="#B71C1C",
            command=self._cancel_shutdown
        )
        # Pack later when needed

    def _build_progress_frame(self):
        self.progress_frame = ctk.CTkFrame(self)
        self.progress_frame.pack(padx=20, pady=10, fill="x")

        # Top row: Current parent folder label
        self.folder_label = ctk.CTkLabel(
            self.progress_frame, text="",
            font=ctk.CTkFont(size=11), text_color="gray",
        )
        self.folder_label.pack(pady=(10, 0), padx=10, anchor="w")

        # Second row: Status Label
        self.status_label = ctk.CTkLabel(self.progress_frame, text="Ready", font=ctk.CTkFont(weight="bold"))
        self.status_label.pack(pady=(2, 5), padx=10, anchor="w")

        # Second row: Overall Progress
        self.overall_progress = ctk.CTkProgressBar(self.progress_frame)
        self.overall_progress.pack(padx=10, pady=5, fill="x")
        self.overall_progress.set(0)

        # Third row: Detail Progress and Stats
        detail_frame = ctk.CTkFrame(self.progress_frame, fg_color="transparent")
        detail_frame.pack(padx=10, pady=(5, 5), fill="x")

        self.detail_progress = ctk.CTkProgressBar(detail_frame, progress_color="#10B981") # Greenish
        self.detail_progress.pack(side="left", fill="x", expand=True, padx=(0, 10))
        self.detail_progress.set(0)

        self.stats_label = ctk.CTkLabel(detail_frame, text="", font=ctk.CTkFont(size=11), width=120, anchor="e")
        self.stats_label.pack(side="right")

        # Fourth row: Batch summary (shown after conversion completes)
        self.summary_label = ctk.CTkLabel(self.progress_frame, text="", font=ctk.CTkFont(size=12))
        self.summary_label.pack(pady=(0, 10), padx=10, anchor="w")

    # ── Browse Dialogs ───────────────────────────────────────────────

    def _browse_input_folder(self):
        folder_path = filedialog.askdirectory(initialdir=self.input_folder_path)
        if folder_path:
            normalized_path = os.path.normpath(folder_path)
            self.input_folder_entry.delete(0, 'end')
            self.input_folder_entry.insert(0, normalized_path)

    def _browse_output_folder(self):
        folder_path = filedialog.askdirectory(initialdir=self.output_folder_path)
        if folder_path:
            normalized_path = os.path.normpath(folder_path)
            self.output_folder_entry.delete(0, 'end')
            self.output_folder_entry.insert(0, normalized_path)

    def _browse_preset_file(self):
        file_path = filedialog.askopenfilename(
            initialdir=os.path.join(self.parent_dir, "config"),
            filetypes=[("JSON files", "*.json")]
        )
        if file_path:
            normalized_path = os.path.normpath(file_path)
            self.preset_file_entry.delete(0, 'end')
            self.preset_file_entry.insert(0, normalized_path)
            self._update_preset_default(normalized_path)

    # ── Callbacks for Thread Updates ─────────────────────────────────

    def _update_status(self, text):
        # the .after method safely updates the GUI from a background thread
        self.after(0, lambda: self.status_label.configure(text=text))

    def _update_folder(self, folder_name):
        display = f"📁  {folder_name}" if folder_name else ""
        self.after(0, lambda: self.folder_label.configure(text=display))

    def _update_overall_progress(self, percent):
        self.after(0, lambda: self.overall_progress.set(percent))

    def _update_detail_progress(self, percent):
        self.after(0, lambda: self.detail_progress.set(percent))
        
    def _update_stats(self, text):
        self.after(0, lambda: self.stats_label.configure(text=text))

    def _update_summary(self, text, color="#10B981"):
        self.after(0, lambda: self.summary_label.configure(text=text, text_color=color))

    def _set_ui_locked(self, locked: bool):
        state = "disabled" if locked else "normal"
        self.after(0, lambda: [w.configure(state=state) for w in self._lockable_widgets])

    # ── Actions ──────────────────────────────────────────────────────

    @staticmethod
    def _explore_folder(path):
        os.startfile(path)

    @staticmethod
    def _update_preset_default(preset_path):
        with open(preset_path, 'r') as f:
            data = json.load(f)
            for preset in data.get("PresetList", []):
                preset["Default"] = True

        with open(preset_path, 'w') as f:
            json.dump(data, f, indent=4)

    def _cancel_shutdown(self):
        os.system("shutdown -a")
        self.cancel_shutdown_button.pack_forget()
        self._update_status("Shutdown cancelled.")
        
    def _open_logs(self):
        from console import get_current_log_file
        current_log = get_current_log_file()
        if current_log and os.path.exists(current_log):
            os.startfile(current_log)
        else:
            log_dir = os.path.join(self.parent_dir, "logs")
            if os.path.exists(log_dir):
                os.startfile(log_dir)
            else:
                self._update_status("Log directory not found.")

    def _check_for_saved_session(self):
        """Called once after window is shown.  If a saved session exists,
        offer the user the option to resume or discard it."""
        if not session_exists(self._session_path):
            return

        state = load_session(self._session_path)
        if state is None:
            # Corrupt / unreadable — silently discard
            clear_session(self._session_path)
            return

        paused_at = state.get("paused_at", "unknown time")
        remaining_imgs = len(state.get("remaining_images", []))
        remaining_vids = len(state.get("remaining_videos", []))

        msg = (
            f"A paused batch was found from {paused_at}.\n\n"
            f"  Remaining images : {remaining_imgs}\n"
            f"  Remaining videos : {remaining_vids}\n\n"
            "Resume where you left off?"
        )
        want_resume = messagebox.askyesno("Resume Paused Batch", msg, icon="question")

        if not want_resume:
            self._discard_saved_session(state)
            return

        # Verify the session is still intact before resuming
        issues = verify_session(state)
        if issues:
            issue_text = "\n".join(f"  • {i}" for i in issues)
            messagebox.showerror(
                "Cannot Resume",
                f"The saved session cannot be resumed:\n\n{issue_text}\n\n"
                "The session will be discarded.",
            )
            self._discard_saved_session(state)
            return

        self._resume_from_saved_session(state)

    def _discard_saved_session(self, state: dict):
        """Clear session file and delete the temp folder from the interrupted run."""
        clear_session(self._session_path)
        temp_folder = state.get("temp_folder", "")
        if temp_folder and os.path.isdir(temp_folder):
            try:
                shutil.rmtree(temp_folder)
            except Exception:
                pass

    def _resume_from_saved_session(self, state: dict):
        """Populate the GUI with config from the saved session and
        launch _process_files in resume mode (skip temp-dir wipe)."""
        # Restore config fields into GUI widgets
        self.input_folder_entry.delete(0, "end")
        self.input_folder_entry.insert(0, state.get("input_folder", ""))
        self.output_folder_entry.delete(0, "end")
        self.output_folder_entry.insert(0, state.get("output_folder", ""))
        self.preset_file_entry.delete(0, "end")
        self.preset_file_entry.insert(0, state.get("preset_file", ""))
        self.quality_entry.delete(0, "end")
        self.quality_entry.insert(0, str(state.get("quality", 85)))
        res = state.get("resolution", [2000, 2000])
        self.resolution_x_entry.delete(0, "end")
        self.resolution_x_entry.insert(0, str(res[0]))
        self.resolution_y_entry.delete(0, "end")
        self.resolution_y_entry.insert(0, str(res[1]))

        self.reorganize_var.set(1 if state.get("do_reorganize", True) else 0)
        self.rename_var.set(1 if state.get("do_rename", True) else 0)
        self.convert_var.set(1 if state.get("do_convert", True) else 0)
        self.play_sound_var.set(1 if state.get("play_sound", True) else 0)
        self.sound_repeat_entry.delete(0, "end")
        self.sound_repeat_entry.insert(0, str(state.get("sound_repeat", 1)))
        self.shutdown_var.set(1 if state.get("do_shutdown", False) else 0)
        self.shutdown_delay_entry.delete(0, "end")
        self.shutdown_delay_entry.insert(0, str(state.get("shutdown_delay_minutes", 1)))

        # Update the summary label to show we're resuming
        self._update_summary(
            f"▶ Resuming paused batch — "
            f"{len(state.get('remaining_images', []))} images, "
            f"{len(state.get('remaining_videos', []))} videos remaining",
            color="#F59E0B",
        )

        # Launch the batch thread in resume mode
        self._batch_state = "running"
        self.start_processing_button.configure(state="disabled", text="PROCESSING...")
        self._pause_btn.grid()
        self._force_stop_btn.grid_remove()
        self._set_ui_locked(True)
        self.overall_progress.set(0)
        self.detail_progress.set(0)
        self.folder_label.configure(text="")

        processing_thread = threading.Thread(
            target=self._process_files, kwargs={"resume_session": state}, daemon=True
        )
        processing_thread.start()

    def _start_processing(self):
        """Launch a fresh batch from the beginning."""
        self._batch_state = "running"
        self.start_processing_button.configure(state="disabled", text="PROCESSING...")
        self._pause_btn.grid()
        self._force_stop_btn.grid_remove()
        self._set_ui_locked(True)
        self.overall_progress.set(0)
        self.detail_progress.set(0)
        self.folder_label.configure(text="")
        self.summary_label.configure(text="")

        processing_thread = threading.Thread(target=self._process_files, daemon=True)
        processing_thread.start()

    # ── Pause / Resume UI state machine ──────────────────────────────

    def _on_start_or_resume(self):
        if self._batch_state == "idle":
            self._start_processing()
        elif self._batch_state == "paused":
            # Guard double-click
            self._batch_state = "running"
            self.start_processing_button.configure(
                state="disabled", text="PROCESSING...",
                fg_color=self._start_btn_default_fg,
                hover_color=self._start_btn_default_hover,
            )
            self._pause_btn.configure(text="⏸ Pause", state="normal")
            self._pause_btn.grid()
            self._force_stop_btn.grid_remove()
            if self.pause_controller:
                self.pause_controller.resume()

    def _on_pause_click(self):
        if self._batch_state != "running":
            return
        confirmed = messagebox.askyesno(
            "Pause Processing",
            "Pause current batch?\n\nThe current file will finish before pausing.",
            icon="question",
        )
        if confirmed:
            self._enter_pausing_ui()
            if self.pause_controller:
                self.pause_controller.request_pause()

    def _on_force_pause_click(self):
        if self._batch_state not in ("pausing", "running"):
            return
        confirmed = messagebox.askyesno(
            "Force Stop",
            "Immediately cancel the current conversion?\n\n"
            "The current file will be re-queued when you resume.",
            icon="warning",
        )
        if confirmed and self.pause_controller:
            self.pause_controller.request_force_stop()

    def _enter_pausing_ui(self):
        """Pause requested — waiting for current file to finish."""
        self._batch_state = "pausing"
        self.after(0, self._apply_pausing_ui)

    def _apply_pausing_ui(self):
        self._pause_btn.configure(text="⏸ Pausing...", state="disabled")
        self._force_stop_btn.grid()

    def _enter_paused_ui(self):
        """Fully paused — start button becomes Resume."""
        self._batch_state = "paused"
        self.after(0, self._apply_paused_ui)

    def _apply_paused_ui(self):
        self.start_processing_button.configure(
            state="normal", text="▶ Resume",
            fg_color="#10B981", hover_color="#059669",
        )
        self._pause_btn.grid_remove()
        self._force_stop_btn.grid_remove()

    def _enter_running_ui(self):
        """Resumed after pause — back to normal running state."""
        self._batch_state = "running"
        self.after(0, self._apply_running_ui)

    def _apply_running_ui(self):
        self.start_processing_button.configure(
            state="disabled", text="PROCESSING...",
            fg_color=self._start_btn_default_fg,
            hover_color=self._start_btn_default_hover,
        )
        self._pause_btn.configure(text="⏸ Pause", state="normal")
        self._pause_btn.grid()
        self._force_stop_btn.grid_remove()

    def _reset_to_idle_ui(self):
        """Called from background thread when batch ends (success/error/cancel)."""
        self._batch_state = "idle"
        self.after(0, self._apply_idle_ui)

    def _apply_idle_ui(self):
        self.start_processing_button.configure(
            state="normal", text=self._start_btn_default_text,
            fg_color=self._start_btn_default_fg,
            hover_color=self._start_btn_default_hover,
        )
        self._pause_btn.grid_remove()
        self._force_stop_btn.grid_remove()
        self._set_ui_locked_direct(False)
        self._update_folder("")

    def _set_ui_locked_direct(self, locked: bool):
        """Apply lock state immediately on the calling thread (main thread only)."""
        state = "disabled" if locked else "normal"
        for w in self._lockable_widgets:
            w.configure(state=state)

    def _count_steps(self, do_convert, do_reorganize, do_rename):
        steps = 0
        if do_convert:
            steps += 1  # conversion phase (images + videos combined)
        if do_reorganize:
            steps += 1
        if do_rename:
            steps += 1
        return steps

    def _process_files(self, resume_session: dict | None = None):
        start_time = time.time()
        is_resuming = resume_session is not None

        # ── Config: prefer saved session values over live GUI when resuming ──
        if is_resuming:
            rs = resume_session
            run_id = rs.get("run_id", datetime.now().strftime("%Y-%m-%d_%H-%M-%S"))
            input_folder = rs["input_folder"]
            output_folder = rs["output_folder"]
            quality = rs.get("quality", 85)
            resolution = tuple(rs.get("resolution", [2000, 2000]))
            preset_file = rs.get("preset_file", "")
            do_convert = rs.get("do_convert", True)
            do_reorganize = rs.get("do_reorganize", True)
            do_rename = rs.get("do_rename", True)
            play_sound = rs.get("play_sound", True)
            sound_repeat = rs.get("sound_repeat", 1)
            do_shutdown = rs.get("do_shutdown", False)
            shutdown_delay = rs.get("shutdown_delay_minutes", 1) * 60
        else:
            run_id = datetime.now().strftime("%Y-%m-%d_%H-%M-%S")
            input_folder = self.input_folder_entry.get()
            output_folder = self.output_folder_entry.get()
            quality = int(self.quality_entry.get())
            resolution_x = int(self.resolution_x_entry.get())
            resolution_y = int(self.resolution_y_entry.get())
            resolution = (resolution_x, resolution_y)
            preset_file = self.preset_file_entry.get()
            do_convert = self.convert_var.get() == 1
            do_reorganize = self.reorganize_var.get() == 1
            do_rename = self.rename_var.get() == 1
            play_sound = self.play_sound_var.get() == 1
            sound_repeat = int(self.sound_repeat_entry.get())
            do_shutdown = self.shutdown_var.get() == 1
            shutdown_delay = int(self.shutdown_delay_entry.get()) * 60

        temp_folder = os.path.join(self.parent_dir, "temp")

        # Setup per-run log file
        setup_run_log(run_id)

        # Track conversion stats (seed from saved session if resuming)
        img_success = resume_session.get("img_success", 0) if is_resuming else 0
        img_failed = resume_session.get("img_failed", 0) if is_resuming else 0
        vid_success = resume_session.get("vid_success", 0) if is_resuming else 0
        vid_failed = resume_session.get("vid_failed", 0) if is_resuming else 0
        input_convert_size = resume_session.get("input_convert_size", 0) if is_resuming else 0
        output_convert_size = 0

        pc: PauseController | None = None

        # Live session dict — updated before every batch call so that on_paused
        # always saves the most recent remaining-file lists.
        session: dict = {}

        try:
            total_steps = self._count_steps(do_convert, do_reorganize, do_rename)
            current_step = 0

            print_header("Batch Rename and Converter UI Running")

            # Only wipe temp on fresh start; resuming reuses existing temp output
            if not is_resuming and os.path.isdir(temp_folder):
                shutil.rmtree(temp_folder)

            if do_convert:
                current_step += 1
                print_step(current_step, total_steps, "Converting files...")

                if is_resuming:
                    # Restore file lists from saved session
                    remaining_images = list(resume_session.get("remaining_images", []))
                    remaining_videos = list(resume_session.get("remaining_videos", []))
                    image_count = resume_session.get("image_count", len(remaining_images))
                    video_count = resume_session.get("video_count", len(remaining_videos))
                    input_convert_size = resume_session.get("input_convert_size", 0)
                else:
                    # Fresh start — collect everything
                    all_images = collect_files(input_folder, IMAGE_EXTENSIONS)
                    all_videos = collect_files(input_folder, VIDEO_EXTENSIONS)
                    remaining_images = list(all_images)
                    remaining_videos = list(all_videos)
                    image_count = len(all_images)
                    video_count = len(all_videos)
                    input_convert_size = get_total_size(all_images + all_videos)

                has_images = image_count > 0
                has_videos = video_count > 0

                if has_images and has_videos:
                    img_weight, vid_weight = 0.5, 0.5
                elif has_images:
                    img_weight, vid_weight = 1.0, 0.0
                else:
                    img_weight, vid_weight = 0.0, 1.0

                # Build session dict for pause-persistence
                session = {
                    "version": 1,
                    "run_id": run_id,
                    "input_folder": input_folder,
                    "output_folder": output_folder,
                    "temp_folder": temp_folder,
                    "preset_file": preset_file,
                    "quality": quality,
                    "resolution": list(resolution),
                    "do_convert": do_convert,
                    "do_reorganize": do_reorganize,
                    "do_rename": do_rename,
                    "play_sound": play_sound,
                    "sound_repeat": sound_repeat,
                    "do_shutdown": do_shutdown,
                    "shutdown_delay_minutes": shutdown_delay // 60,
                    "remaining_images": remaining_images,
                    "remaining_videos": remaining_videos,
                    "img_success": img_success,
                    "img_failed": img_failed,
                    "vid_success": vid_success,
                    "vid_failed": vid_failed,
                    "image_count": image_count,
                    "video_count": video_count,
                    "input_convert_size": input_convert_size,
                }

                # Create PauseController — on_paused saves the live session dict
                pc = PauseController()
                pc.on_resumed = self._enter_running_ui
                self.pause_controller = pc

                def _on_paused_save():
                    # Use live trackers when available — they hold the precise
                    # remaining list at the exact pause checkpoint inside the
                    # batch function (before check_and_wait unblocks).
                    if _img_tracker:
                        session["remaining_images"] = list(_img_tracker)
                    if _vid_tracker:
                        session["remaining_videos"] = list(_vid_tracker)
                    # Update snapshot with latest counts before saving
                    session["img_success"] = img_success
                    session["img_failed"] = img_failed
                    session["vid_success"] = vid_success
                    session["vid_failed"] = vid_failed
                    save_session(session, self._session_path)
                    self._enter_paused_ui()

                pc.on_paused = _on_paused_save

                # Mutable trackers — updated in-place inside batch functions
                # before each check_and_wait() so _on_paused_save always sees
                # the correct remaining list at the exact pause point.
                _img_tracker: list = []
                _vid_tracker: list = []

                # ── Convert images ────────────────────────────────────────────
                if has_images and remaining_images:
                    self._update_detail_progress(0)
                    while remaining_images:
                        already_done = image_count - len(remaining_images)
                        batch_count = len(remaining_images)
                        # Keep session remaining list current before each batch
                        session["remaining_images"] = remaining_images

                        def img_progress(p, done=already_done, bc=batch_count):
                            self._update_overall_progress(
                                (done + p * bc) / image_count * img_weight
                            )

                        s, f, remaining_images = batch_convert_images(
                            input_folder, temp_folder, quality, resolution,
                            status_callback=self._update_status,
                            progress_callback=img_progress,
                            detail_progress_callback=self._update_detail_progress,
                            stats_callback=self._update_stats,
                            folder_callback=self._update_folder,
                            file_list=remaining_images,
                            pause_controller=pc,
                            remaining_tracker=_img_tracker,
                        )
                        img_success += s
                        img_failed += f
                        session["img_success"] = img_success
                        session["img_failed"] = img_failed
                        session["remaining_images"] = remaining_images
                        if remaining_images:
                            pc.pause_pipeline()
                    # Image phase done — clear tracker so _on_paused_save does
                    # not write the stale last-item value during video-phase pause.
                    _img_tracker.clear()

                # ── Convert videos ────────────────────────────────────────────
                if has_videos and remaining_videos:
                    self._update_detail_progress(0)
                    while remaining_videos:
                        already_done = video_count - len(remaining_videos)
                        batch_count = len(remaining_videos)
                        session["remaining_videos"] = remaining_videos

                        def vid_progress(p, done=already_done, bc=batch_count):
                            self._update_overall_progress(
                                img_weight + (done + p * bc) / video_count * vid_weight
                            )

                        s, f, remaining_videos = batch_convert_videos(
                            input_folder, temp_folder, preset_file,
                            status_callback=self._update_status,
                            progress_callback=vid_progress,
                            detail_progress_callback=self._update_detail_progress,
                            stats_callback=self._update_stats,
                            folder_callback=self._update_folder,
                            file_list=remaining_videos,
                            pause_controller=pc,
                            remaining_tracker=_vid_tracker,
                        )
                        vid_success += s
                        vid_failed += f
                        session["vid_success"] = vid_success
                        session["vid_failed"] = vid_failed
                        session["remaining_videos"] = remaining_videos
                        if remaining_videos:
                            pc.pause_pipeline()
                    # Video phase done — clear tracker.
                    _vid_tracker.clear()

                if not has_images and not has_videos:
                    self._update_status("No files found to convert.")
                    print_success("No files found to convert.")

                self._update_overall_progress(1.0)
                self._update_stats("")

                # Show batch summary in GUI
                total_failed = img_failed + vid_failed
                output_image_files = collect_files(temp_folder, (".jpg",))
                output_video_files = collect_files(temp_folder, (".mp4",))
                output_convert_size = get_total_size(output_image_files + output_video_files)

                if has_images or has_videos:
                    summary_text, summary_color = build_conversion_summary(
                        input_size=input_convert_size,
                        output_size=output_convert_size,
                        image_count=img_success,
                        video_count=vid_success,
                        failed_count=total_failed,
                    )
                    self._update_summary(summary_text, color=summary_color)
            else:
                self._update_status("Copying files...")
                shutil.copytree(input_folder, temp_folder, dirs_exist_ok=True)

            self._update_detail_progress(0)

            if do_reorganize:
                current_step += 1
                print_step(current_step, total_steps, "Reorganizing files...")
                self._update_status(f"Step {current_step}/{total_steps}: Reorganizing files...")
                reorganize_files(temp_folder, status_callback=self._update_status)

            if do_rename:
                current_step += 1
                print_step(current_step, total_steps, "Renaming files...")
                self._update_status(f"Step {current_step}/{total_steps}: Renaming files...")
                rename_files(temp_folder, status_callback=self._update_status)

            # Move results from temp folder to output folder
            self._update_status("Finalizing output...")
            if os.path.isdir(temp_folder):
                for item in os.listdir(temp_folder):
                    src = os.path.join(temp_folder, item)
                    dst = os.path.join(output_folder, item)
                    if os.path.isdir(dst):
                        shutil.rmtree(dst)
                    elif os.path.isfile(dst):
                        os.remove(dst)
                    shutil.move(src, output_folder)

            if os.path.isdir(temp_folder):
                shutil.rmtree(temp_folder)

            # Final summary
            elapsed = time.time() - start_time
            minutes, seconds = divmod(int(elapsed), 60)
            time_str = f"{minutes:02d}:{seconds:02d}"

            self._update_status(f"✓ Processing complete in {time_str}!")
            self._update_overall_progress(1.0)
            print_success(f"Processing complete in {time_str}.")

            if do_convert:
                print_summary(
                    img_success,
                    img_failed,
                    vid_success,
                    vid_failed,
                    time_str,
                    input_size=format_size(input_convert_size),
                    output_size=format_size(output_convert_size),
                    saved_size=format_size(max(input_convert_size - output_convert_size, 0)),
                )

        except Exception as e:
            error_msg = f"✗ Error: {e}"
            self._update_status(error_msg)
            self._update_summary(f"✗ Processing failed", color="#EF4444")
            print_error(f"Processing failed: {e}")
            import traceback
            print_error(traceback.format_exc())

        finally:
            if pc:
                pc.reset()
            self.pause_controller = None
            # Session file: clear on normal completion / error.
            # It is kept alive only while the batch is paused.
            if self._batch_state != "paused":
                clear_session(self._session_path)
            self._reset_to_idle_ui()

        # Post-processing options
        if play_sound:
            for _ in range(sound_repeat):
                winsound.PlaySound(os.path.join(self.current_dir, 'Complete.wav'), winsound.SND_FILENAME)

        if do_shutdown:
            os.system(f"shutdown /s /t {shutdown_delay}")
            self.after(0, lambda: self.cancel_shutdown_button.pack(padx=20, pady=5, fill="x"))


if __name__ == "__main__":
    app = App()
    app.mainloop()
