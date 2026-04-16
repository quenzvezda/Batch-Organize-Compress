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
from extract import check_rar_available, auto_extract_archives, ARCHIVE_EXTENSIONS
from password_vault import load_passwords, save_passwords

# Set CustomTkinter theme
ctk.set_appearance_mode("System")  # Modes: "System" (standard), "Dark", "Light"
ctk.set_default_color_theme("blue")  # Themes: "blue" (standard), "green", "dark-blue"


def _show_fatal_error_dialog(title: str, details: str, log_path: str | None = None) -> None:
    """Show a copyable error dialog for fatal startup/runtime failures."""
    import tkinter as tk
    from tkinter import scrolledtext

    root = tk.Tk()
    root.withdraw()

    win = tk.Toplevel(root)
    win.title(title)
    win.geometry("900x600")
    win.minsize(700, 400)

    frame = tk.Frame(win, padx=12, pady=12)
    frame.pack(fill="both", expand=True)

    tk.Label(frame, text=title, font=("Segoe UI", 12, "bold")).pack(anchor="w")
    if log_path:
        tk.Label(frame, text=f"Log file: {log_path}", fg="gray").pack(anchor="w", pady=(2, 8))
    else:
        tk.Label(frame, text="Copy the error below:", fg="gray").pack(anchor="w", pady=(2, 8))

    text = scrolledtext.ScrolledText(frame, wrap="word")
    text.pack(fill="both", expand=True)
    text.insert("1.0", details)
    text.configure(state="disabled")

    button_row = tk.Frame(frame)
    button_row.pack(fill="x", pady=(10, 0))

    def copy_text():
        root.clipboard_clear()
        root.clipboard_append(details)
        root.update()

    tk.Button(button_row, text="Copy", command=copy_text).pack(side="left")
    tk.Button(button_row, text="Close", command=root.destroy).pack(side="right")

    win.protocol("WM_DELETE_WINDOW", root.destroy)
    win.transient(root)
    win.grab_set()
    root.deiconify()
    root.mainloop()


def _get_resume_staged_lists(state: dict) -> tuple[list[str], list[str]]:
    """Return staged image/video queues for a paused session."""
    extract_staging = state.get("extract_staging", "")
    staged_images = list(state.get("remaining_staged_images", []))
    staged_videos = list(state.get("remaining_staged_videos", []))

    if extract_staging and os.path.isdir(extract_staging):
        if not staged_images:
            staged_images = collect_files(extract_staging, IMAGE_EXTENSIONS)
        if not staged_videos:
            staged_videos = collect_files(extract_staging, VIDEO_EXTENSIONS)

    return staged_images, staged_videos


def _get_resume_staged_counts(state: dict) -> tuple[int, int]:
    """Return staged image/video counts for a paused session."""
    staged_images, staged_videos = _get_resume_staged_lists(state)

    image_count = state.get("staged_image_count", 0)
    if image_count <= 0:
        image_count = len(staged_images)

    video_count = state.get("staged_video_count", 0)
    if video_count <= 0:
        video_count = len(staged_videos)

    return image_count, video_count


def _get_resume_item_counts(state: dict) -> tuple[int, int]:
    """Return total remaining image/video counts for a saved resume session."""
    remaining_images = len(state.get("remaining_images", []))
    remaining_videos = len(state.get("remaining_videos", []))
    staged_images, staged_videos = _get_resume_staged_lists(state)
    return remaining_images + len(staged_images), remaining_videos + len(staged_videos)


def _get_resume_archive_count(state: dict) -> int:
    """Return the number of archives still waiting to be extracted."""
    return len(state.get("remaining_archives", []))


def _apply_pause_snapshot(
    session: dict,
    session_path: str,
    *,
    phase: str,
    archive_tracker: list,
    img_tracker: list,
    vid_tracker: list,
    staged_img_tracker: list,
    staged_vid_tracker: list,
    img_success: int,
    img_failed: int,
    vid_success: int,
    vid_failed: int,
) -> None:
    """Persist a pause snapshot tailored to the current pipeline phase."""
    if phase == "extract":
        session["remaining_archives"] = list(archive_tracker)
        session["remaining_images"] = []
        session["remaining_videos"] = []
        session["remaining_staged_images"] = []
        session["remaining_staged_videos"] = []
    else:
        if archive_tracker:
            session["remaining_archives"] = list(archive_tracker)
        if img_tracker:
            session["remaining_images"] = list(img_tracker)
        if vid_tracker:
            session["remaining_videos"] = list(vid_tracker)
        if staged_img_tracker:
            session["remaining_staged_images"] = list(staged_img_tracker)
        if staged_vid_tracker:
            session["remaining_staged_videos"] = list(staged_vid_tracker)

    session["img_success"] = img_success
    session["img_failed"] = img_failed
    session["vid_success"] = vid_success
    session["vid_failed"] = vid_failed
    save_session(session, session_path)


class App(ctk.CTk):
    def __init__(self):
        super().__init__()
        self.title("Batch Rename and Converter")
        # Set window size and prevent resizing for cleaner look
        self.geometry("700x800")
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

        # Archive extraction settings
        self._passwords_path = os.path.join(self.parent_dir, "config", "archive_passwords.json")
        self._rar_available = check_rar_available()

        # Variables
        self.reorganize_var = ctk.IntVar(value=1)
        self.rename_var = ctk.IntVar(value=1)
        self.convert_var = ctk.IntVar(value=1)
        self.play_sound_var = ctk.IntVar(value=1)
        self.shutdown_var = ctk.IntVar(value=0)
        self.extract_var = ctk.IntVar(value=1)

        # Batch state machine: idle | running | pausing | paused
        self._batch_state = "idle"
        self.pause_controller: PauseController | None = None

        # Build UI
        self._build_header()
        self._build_folder_frame()
        self._build_checkbox_frame()
        self._build_settings_frame()
        self._build_options_frame()
        self._build_password_vault_frame()
        self._build_action_buttons()
        self._build_progress_frame()

        # Collected list of all widgets to disable during processing
        self._lockable_widgets: list = [
            self.input_folder_entry, self.output_folder_entry, self.preset_file_entry,
            self._browse_input_btn, self._browse_output_btn, self._browse_preset_btn,
            self.reorganize_check, self.rename_check, self.convert_check, self.extract_check,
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
        self.extract_check = ctk.CTkCheckBox(frame, text="Auto-Extract", variable=self.extract_var)
        self.extract_check.pack(side="left", padx=20)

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

    def _build_password_vault_frame(self):
        """Collapsible password vault section for archive extraction passwords."""
        outer = ctk.CTkFrame(self, fg_color="transparent")
        outer.pack(padx=20, pady=(0, 5), fill="x")

        # Header row: toggle button + optional RAR warning
        header_row = ctk.CTkFrame(outer, fg_color="transparent")
        header_row.pack(fill="x")

        self._vault_toggle_btn = ctk.CTkButton(
            header_row,
            text="▶ Archive Passwords",
            font=ctk.CTkFont(size=12, weight="bold"),
            fg_color="transparent",
            text_color=("gray20", "gray80"),
            hover_color=("gray90", "gray20"),
            anchor="w",
            command=self._toggle_vault,
        )
        self._vault_toggle_btn.pack(side="left", fill="x", expand=True)

        self._rar_warning_label = ctk.CTkLabel(
            header_row, text="",
            font=ctk.CTkFont(size=10), text_color="#F59E0B",
        )
        self._rar_warning_label.pack(side="right", padx=(0, 5))

        if not self._rar_available:
            self._rar_warning_label.configure(text="⚠ unrar not found — RAR disabled")

        # Collapsible content (hidden by default)
        self._vault_content = ctk.CTkFrame(outer)

        # Add-password row
        add_row = ctk.CTkFrame(self._vault_content, fg_color="transparent")
        add_row.pack(fill="x", padx=10, pady=(8, 4))

        self._new_password_entry = ctk.CTkEntry(
            add_row, show="*", placeholder_text="New password...", width=260
        )
        self._new_password_entry.pack(side="left", padx=(0, 5))
        ctk.CTkButton(add_row, text="+ Add", width=70, command=self._add_vault_password).pack(side="left")

        # Scrollable password list
        self._vault_list_frame = ctk.CTkScrollableFrame(self._vault_content, height=80)
        self._vault_list_frame.pack(fill="x", padx=10, pady=(0, 8))

        self._refresh_vault_list()

    def _toggle_vault(self):
        if self._vault_content.winfo_ismapped():
            self._vault_content.pack_forget()
            self._vault_toggle_btn.configure(text="▶ Archive Passwords")
        else:
            self._vault_content.pack(fill="x", pady=(2, 0))
            self._vault_toggle_btn.configure(text="▼ Archive Passwords")

    def _add_vault_password(self):
        pwd = self._new_password_entry.get().strip()
        if not pwd:
            return
        passwords = load_passwords(self._passwords_path)
        if pwd not in passwords:
            passwords.append(pwd)
            save_passwords(passwords, self._passwords_path)
        self._new_password_entry.delete(0, 'end')
        self._refresh_vault_list()

    def _remove_vault_password(self, pwd: str):
        passwords = load_passwords(self._passwords_path)
        if pwd in passwords:
            passwords.remove(pwd)
            save_passwords(passwords, self._passwords_path)
        self._refresh_vault_list()

    def _refresh_vault_list(self):
        for w in self._vault_list_frame.winfo_children():
            w.destroy()
        passwords = load_passwords(self._passwords_path)
        if not passwords:
            ctk.CTkLabel(
                self._vault_list_frame,
                text="No passwords stored",
                text_color="gray",
                font=ctk.CTkFont(size=11),
            ).pack(anchor="w", padx=5, pady=5)
            return
        for pwd in passwords:
            row = ctk.CTkFrame(self._vault_list_frame, fg_color="transparent")
            row.pack(fill="x", pady=2)
            ctk.CTkLabel(
                row,
                text="●" * min(len(pwd), 12),
                font=ctk.CTkFont(size=12),
                anchor="w",
            ).pack(side="left", fill="x", expand=True, padx=(5, 0))
            ctk.CTkButton(
                row, text="✕", width=30, height=24,
                fg_color="#EF4444", hover_color="#DC2626",
                command=lambda p=pwd: self._remove_vault_password(p),
            ).pack(side="right", padx=(0, 5))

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

        self.extract_warning_label = ctk.CTkLabel(
            self.progress_frame, text="",
            font=ctk.CTkFont(size=11), text_color="#F59E0B",
        )
        self.extract_warning_label.pack(pady=(0, 5), padx=10, anchor="w")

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

    def _update_extract_warning(self, text: str, color: str = "#F59E0B"):
        self.after(0, lambda: self.extract_warning_label.configure(
            text=text, text_color=color
        ))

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
        remaining_imgs, remaining_vids = _get_resume_item_counts(state)
        remaining_archives = _get_resume_archive_count(state)

        msg = (
            f"A paused batch was found from {paused_at}.\n\n"
            f"  Remaining images : {remaining_imgs}\n"
            f"  Remaining videos : {remaining_vids}\n\n"
            "Resume where you left off?"
        )
        if remaining_archives:
            msg = (
                f"A paused batch was found from {paused_at}.\n\n"
                f"  Remaining archives : {remaining_archives}\n"
                f"  Remaining images   : {remaining_imgs}\n"
                f"  Remaining videos   : {remaining_vids}\n\n"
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
        staging = state.get("extract_staging", "")
        if staging and os.path.isdir(staging):
            try:
                shutil.rmtree(staging)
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

    def _count_steps(self, do_extract, do_convert, do_reorganize, do_rename):
        steps = 0
        if do_extract:
            steps += 1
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
            do_extract = rs.get("do_extract", False)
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
            do_extract = self.extract_var.get() == 1
            play_sound = self.play_sound_var.get() == 1
            sound_repeat = int(self.sound_repeat_entry.get())
            do_shutdown = self.shutdown_var.get() == 1
            shutdown_delay = int(self.shutdown_delay_entry.get()) * 60

        temp_folder = os.path.join(self.parent_dir, "temp")
        extract_staging = os.path.join(self.parent_dir, "temp_extract")
        os.makedirs(temp_folder, exist_ok=True)

        # Setup per-run log file
        setup_run_log(run_id)
        self._update_extract_warning("")

        # Track conversion stats (seed from saved session if resuming)
        img_success = resume_session.get("img_success", 0) if is_resuming else 0
        img_failed = resume_session.get("img_failed", 0) if is_resuming else 0
        vid_success = resume_session.get("vid_success", 0) if is_resuming else 0
        vid_failed = resume_session.get("vid_failed", 0) if is_resuming else 0
        input_convert_size = resume_session.get("input_convert_size", 0) if is_resuming else 0
        output_convert_size = 0

        pc: PauseController | None = PauseController()
        pc.on_resumed = self._enter_running_ui
        self.pause_controller = pc

        # Live trackers used by on_paused() to persist the exact remaining queue.
        _archive_tracker: list = []
        _img_tracker: list = []
        _vid_tracker: list = []
        _staged_img_tracker: list = []
        _staged_vid_tracker: list = []

        # Base session snapshot — later updated with conversion counts.
        session: dict = {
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
            "remaining_archives": list(resume_session.get("remaining_archives", [])) if is_resuming else [],
            "remaining_images": list(resume_session.get("remaining_images", [])) if is_resuming else [],
            "remaining_videos": list(resume_session.get("remaining_videos", [])) if is_resuming else [],
            "remaining_staged_images": list(resume_session.get("remaining_staged_images", [])) if is_resuming else [],
            "remaining_staged_videos": list(resume_session.get("remaining_staged_videos", [])) if is_resuming else [],
            "img_success": img_success,
            "img_failed": img_failed,
            "vid_success": vid_success,
            "vid_failed": vid_failed,
            "image_count": resume_session.get("image_count", 0) if is_resuming else 0,
            "video_count": resume_session.get("video_count", 0) if is_resuming else 0,
            "input_convert_size": input_convert_size,
            "do_extract": do_extract,
            "extract_staging": extract_staging,
            "staged_image_count": resume_session.get("staged_image_count", 0) if is_resuming else 0,
            "staged_video_count": resume_session.get("staged_video_count", 0) if is_resuming else 0,
        }
        phase_state = {"name": "extract" if do_extract else "convert"}

        def _on_paused_save():
            _apply_pause_snapshot(
                session,
                self._session_path,
                phase=phase_state["name"],
                archive_tracker=_archive_tracker,
                img_tracker=_img_tracker,
                vid_tracker=_vid_tracker,
                staged_img_tracker=_staged_img_tracker,
                staged_vid_tracker=_staged_vid_tracker,
                img_success=img_success,
                img_failed=img_failed,
                vid_success=vid_success,
                vid_failed=vid_failed,
            )
            self._enter_paused_ui()

        pc.on_paused = _on_paused_save

        try:
            total_steps = self._count_steps(do_extract, do_convert, do_reorganize, do_rename)
            current_step = 0

            print_header("Batch Rename and Converter UI Running")

            # ── Step: Auto-extract archives ───────────────────────────────────
            if do_extract:
                current_step += 1
                self._update_status(f"Step {current_step}/{total_steps}: Extracting archives...")
                print_step(current_step, total_steps, "Extracting archives...")

                remaining_archives = list(session.get("remaining_archives", []))
                passwords = load_passwords(self._passwords_path)
                extract_result = None

                if remaining_archives:
                    if os.path.isdir(extract_staging):
                        print_step(current_step, total_steps, "Resuming archive extraction queue.")
                        extract_result = auto_extract_archives(
                            input_folder, extract_staging, passwords,
                            status_callback=self._update_status,
                            rar_available=self._rar_available,
                            pause_controller=pc,
                            archive_paths=remaining_archives,
                            remaining_tracker=_archive_tracker,
                        )
                    else:
                        print_error("Staging folder missing on resume; re-extracting archives...")
                        session["remaining_archives"] = []
                        remaining_archives = []

                if extract_result is None:
                    if is_resuming and os.path.isdir(extract_staging):
                        print_step(current_step, total_steps, "Using existing extracted staging folder.")
                    else:
                        if is_resuming and not os.path.isdir(extract_staging):
                            print_error("Staging folder missing on resume; re-extracting archives...")
                        if os.path.isdir(extract_staging):
                            shutil.rmtree(extract_staging)
                        extract_result = auto_extract_archives(
                            input_folder, extract_staging, passwords,
                            status_callback=self._update_status,
                            rar_available=self._rar_available,
                            pause_controller=pc,
                            remaining_tracker=_archive_tracker,
                        )

                if extract_result is not None:
                    if extract_result.failed:
                        n_failed = len(extract_result.failed)
                        warning = f"⚠ {n_failed} archive{'s' if n_failed > 1 else ''} failed to extract"
                        self._update_extract_warning(warning)
                        for arc_path, reason in extract_result.failed:
                            print_error(f"Failed to extract {os.path.basename(arc_path)}: {reason}")
                    if extract_result.succeeded:
                        print_success(f"Extracted {len(extract_result.succeeded)} archive(s) to staging.")
                    session["remaining_archives"] = list(extract_result.remaining_archives)
                _archive_tracker.clear()

                if pc.is_pause_requested:
                    pc.pause_pipeline()


            # Only wipe temp on fresh start; resuming reuses existing temp output
            if not is_resuming and os.path.isdir(temp_folder):
                shutil.rmtree(temp_folder)

            if do_convert:
                phase_state["name"] = "convert"
                current_step += 1
                print_step(current_step, total_steps, "Converting files...")

                if is_resuming:
                    # Restore file lists from saved session
                    remaining_images = list(resume_session.get("remaining_images", []))
                    remaining_videos = list(resume_session.get("remaining_videos", []))
                    image_count = resume_session.get("image_count", len(remaining_images))
                    video_count = resume_session.get("video_count", len(remaining_videos))
                    input_convert_size = resume_session.get("input_convert_size", 0)
                    remaining_staged_images, remaining_staged_videos = _get_resume_staged_lists(resume_session)
                    staged_image_count, staged_video_count = _get_resume_staged_counts(resume_session)
                else:
                    # Fresh start — collect everything
                    all_images = collect_files(input_folder, IMAGE_EXTENSIONS)
                    all_videos = collect_files(input_folder, VIDEO_EXTENSIONS)
                    remaining_images = list(all_images)
                    remaining_videos = list(all_videos)
                    image_count = len(all_images)
                    video_count = len(all_videos)
                    input_convert_size = get_total_size(all_images + all_videos)
                    if do_extract and os.path.isdir(extract_staging):
                        staged_images = collect_files(extract_staging, IMAGE_EXTENSIONS)
                        staged_videos = collect_files(extract_staging, VIDEO_EXTENSIONS)
                    else:
                        staged_images = []
                        staged_videos = []
                    staged_image_count = len(staged_images)
                    staged_video_count = len(staged_videos)
                    remaining_staged_images = list(staged_images)
                    remaining_staged_videos = list(staged_videos)
                    input_convert_size += get_total_size(staged_images + staged_videos)

                total_image_count = image_count + staged_image_count
                total_video_count = video_count + staged_video_count
                has_images = total_image_count > 0
                has_videos = total_video_count > 0

                if has_images and has_videos:
                    img_weight, vid_weight = 0.5, 0.5
                elif has_images:
                    img_weight, vid_weight = 1.0, 0.0
                else:
                    img_weight, vid_weight = 0.0, 1.0

                session.update({
                    "remaining_images": remaining_images,
                    "remaining_videos": remaining_videos,
                    "img_success": img_success,
                    "img_failed": img_failed,
                    "vid_success": vid_success,
                    "vid_failed": vid_failed,
                    "image_count": image_count,
                    "video_count": video_count,
                    "input_convert_size": input_convert_size,
                    "remaining_staged_images": remaining_staged_images,
                    "remaining_staged_videos": remaining_staged_videos,
                    "staged_image_count": staged_image_count,
                    "staged_video_count": staged_video_count,
                })

                # ── Convert images ────────────────────────────────────────────
                if has_images and remaining_images:
                    self._update_detail_progress(0)
                    while remaining_images:
                        already_done = image_count - len(remaining_images)
                        batch_count = len(remaining_images)
                        # Keep session remaining list current before each batch
                        session["remaining_images"] = remaining_images

                        def img_progress(p, done=already_done, bc=batch_count, total=total_image_count):
                            self._update_overall_progress(
                                (done + p * bc) / total * img_weight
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

                # ── Convert staged images (from extracted archives) ────────────
                if has_images and remaining_staged_images and do_extract:
                    self._update_detail_progress(0)
                    while remaining_staged_images:
                        already_done = image_count + (staged_image_count - len(remaining_staged_images))
                        batch_count = len(remaining_staged_images)
                        session["remaining_staged_images"] = remaining_staged_images

                        def staged_img_progress(p, done=already_done, bc=batch_count,
                                                total=total_image_count):
                            self._update_overall_progress(
                                (done + p * bc) / total * img_weight
                            )

                        s, f, remaining_staged_images = batch_convert_images(
                            extract_staging, temp_folder, quality, resolution,
                            status_callback=self._update_status,
                            progress_callback=staged_img_progress,
                            detail_progress_callback=self._update_detail_progress,
                            stats_callback=self._update_stats,
                            folder_callback=self._update_folder,
                            file_list=remaining_staged_images,
                            pause_controller=pc,
                            remaining_tracker=_staged_img_tracker,
                        )
                        img_success += s
                        img_failed += f
                        session["img_success"] = img_success
                        session["img_failed"] = img_failed
                        session["remaining_staged_images"] = remaining_staged_images
                        if remaining_staged_images:
                            pc.pause_pipeline()
                    _staged_img_tracker.clear()

                # ── Convert videos ────────────────────────────────────────────
                if has_videos and remaining_videos:
                    self._update_detail_progress(0)
                    while remaining_videos:
                        already_done = video_count - len(remaining_videos)
                        batch_count = len(remaining_videos)
                        session["remaining_videos"] = remaining_videos

                        def vid_progress(p, done=already_done, bc=batch_count, total=total_video_count):
                            self._update_overall_progress(
                                img_weight + (done + p * bc) / total * vid_weight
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

                # ── Convert staged videos (from extracted archives) ────────────
                if has_videos and remaining_staged_videos and do_extract:
                    self._update_detail_progress(0)
                    while remaining_staged_videos:
                        already_done = video_count + (staged_video_count - len(remaining_staged_videos))
                        batch_count = len(remaining_staged_videos)
                        session["remaining_staged_videos"] = remaining_staged_videos

                        def staged_vid_progress(p, done=already_done, bc=batch_count,
                                                 total=total_video_count):
                            self._update_overall_progress(
                                img_weight + (done + p * bc) / total * vid_weight
                            )

                        s, f, remaining_staged_videos = batch_convert_videos(
                            extract_staging, temp_folder, preset_file,
                            status_callback=self._update_status,
                            progress_callback=staged_vid_progress,
                            detail_progress_callback=self._update_detail_progress,
                            stats_callback=self._update_stats,
                            folder_callback=self._update_folder,
                            file_list=remaining_staged_videos,
                            pause_controller=pc,
                            remaining_tracker=_staged_vid_tracker,
                        )
                        vid_success += s
                        vid_failed += f
                        session["vid_success"] = vid_success
                        session["vid_failed"] = vid_failed
                        session["remaining_staged_videos"] = remaining_staged_videos
                        if remaining_staged_videos:
                            pc.pause_pipeline()
                    _staged_vid_tracker.clear()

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
                if do_extract:
                    shutil.copytree(
                        input_folder, temp_folder, dirs_exist_ok=True,
                        ignore=shutil.ignore_patterns(*[f'*{ext}' for ext in ARCHIVE_EXTENSIONS])
                    )
                    if os.path.isdir(extract_staging):
                        shutil.copytree(extract_staging, temp_folder, dirs_exist_ok=True)
                else:
                    shutil.copytree(input_folder, temp_folder, dirs_exist_ok=True)

            if (do_reorganize or do_rename) and not os.path.isdir(temp_folder):
                self._update_status("Preparing files...")
                if do_extract:
                    shutil.copytree(
                        input_folder, temp_folder, dirs_exist_ok=True,
                        ignore=shutil.ignore_patterns(*[f'*{ext}' for ext in ARCHIVE_EXTENSIONS])
                    )
                    if os.path.isdir(extract_staging):
                        shutil.copytree(extract_staging, temp_folder, dirs_exist_ok=True)
                else:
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
            trace_text = traceback.format_exc()
            print_error(trace_text)
            try:
                log_dir = os.path.join(self.parent_dir, "logs")
                os.makedirs(log_dir, exist_ok=True)
                error_log = os.path.join(log_dir, "runtime_error.log")
                with open(error_log, "w", encoding="utf-8") as f:
                    f.write(trace_text)
                self.after(0, lambda: _show_fatal_error_dialog(
                    "Processing Failed",
                    trace_text,
                    error_log,
                ))
            except Exception:
                pass

        finally:
            if pc:
                pc.reset()
            self.pause_controller = None
            # Session file: clear on normal completion / error.
            # It is kept alive only while the batch is paused.
            if self._batch_state != "paused":
                clear_session(self._session_path)
            if self._batch_state != "paused" and os.path.isdir(extract_staging):
                try:
                    shutil.rmtree(extract_staging)
                except Exception:
                    pass
            self._reset_to_idle_ui()

        # Post-processing options
        if play_sound:
            for _ in range(sound_repeat):
                winsound.PlaySound(os.path.join(self.current_dir, 'Complete.wav'), winsound.SND_FILENAME)

        if do_shutdown:
            os.system(f"shutdown /s /t {shutdown_delay}")
            self.after(0, lambda: self.cancel_shutdown_button.pack(padx=20, pady=5, fill="x"))


if __name__ == "__main__":
    try:
        app = App()
        app.mainloop()
    except Exception:
        import traceback

        error_text = traceback.format_exc()
        print(error_text)
        log_dir = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "logs")
        os.makedirs(log_dir, exist_ok=True)
        error_log = os.path.join(log_dir, "startup_error.log")
        try:
            with open(error_log, "w", encoding="utf-8") as f:
                f.write(error_text)
        except Exception:
            error_log = None
        try:
            _show_fatal_error_dialog("Startup Error", error_text, error_log)
        except Exception:
            pass
        raise
