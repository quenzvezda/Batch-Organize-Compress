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

    def _process_files(self):
        start_time = time.time()
        run_id = datetime.now().strftime("%Y-%m-%d_%H-%M-%S")

        # Read all GUI values upfront (avoid thread-safety issues with Tk)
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

        # Track conversion stats
        img_success, img_failed = 0, 0
        vid_success, vid_failed = 0, 0
        input_convert_size = 0
        output_convert_size = 0

        pc: PauseController | None = None

        try:
            total_steps = self._count_steps(do_convert, do_reorganize, do_rename)
            current_step = 0

            print_header("Batch Rename and Converter UI Running")

            if os.path.isdir(temp_folder):
                shutil.rmtree(temp_folder)

            if do_convert:
                current_step += 1
                print_step(current_step, total_steps, "Converting files...")

                # Count files to determine progress bar weights
                input_image_files = collect_files(input_folder, IMAGE_EXTENSIONS)
                input_video_files = collect_files(input_folder, VIDEO_EXTENSIONS)
                image_count = len(input_image_files)
                video_count = len(input_video_files)
                input_convert_size = get_total_size(input_image_files + input_video_files)
                has_images = image_count > 0
                has_videos = video_count > 0

                if has_images and has_videos:
                    img_weight, vid_weight = 0.5, 0.5
                elif has_images:
                    img_weight, vid_weight = 1.0, 0.0
                else:
                    img_weight, vid_weight = 0.0, 1.0

                # Create PauseController for this run
                pc = PauseController()
                pc.on_paused = self._enter_paused_ui
                pc.on_resumed = self._enter_running_ui
                self.pause_controller = pc

                # Convert images — while loop for pause/resume support
                if has_images:
                    self._update_detail_progress(0)
                    remaining_images = list(input_image_files)
                    while remaining_images:
                        already_done = image_count - len(remaining_images)
                        batch_count = len(remaining_images)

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
                        )
                        img_success += s
                        img_failed += f
                        if remaining_images:
                            # Force-stop triggered — wait for resume signal
                            pc.pause_pipeline()

                # Convert videos — while loop for pause/resume support
                if has_videos:
                    self._update_detail_progress(0)
                    remaining_videos = list(input_video_files)
                    while remaining_videos:
                        already_done = video_count - len(remaining_videos)
                        batch_count = len(remaining_videos)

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
                        )
                        vid_success += s
                        vid_failed += f
                        if remaining_videos:
                            pc.pause_pipeline()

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
