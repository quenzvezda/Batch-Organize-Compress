//! UI localization strings for English (default) and Bahasa Indonesia.
use batch_mover::settings::Language;

pub(super) struct Strings {
    // Top toolbar
    pub toggle_sidebar_tip: &'static str,
    pub step_setup: &'static str,
    pub step_review: &'static str,
    pub step_process: &'static str,
    pub top_tools: &'static str,
    pub top_tools_tip_ok: &'static str,
    pub top_tools_tip_warn: &'static str,
    pub top_logs: &'static str,
    pub top_logs_tip: &'static str,
    pub top_settings: &'static str,
    pub top_settings_tip: &'static str,

    // Sidebar
    pub sidebar_locked: &'static str,
    pub sidebar_folders: &'static str,
    pub sidebar_archived_short: &'static str,
    pub sidebar_archived_tip: &'static str,
    pub sidebar_source: &'static str,
    pub sidebar_destination: &'static str,
    pub sidebar_archived_originals: &'static str,
    pub sidebar_browse_tip: &'static str,
    pub sidebar_open_tip: &'static str,
    pub sidebar_missing_folder_tip: &'static str,
    pub sidebar_conversion: &'static str,
    pub sidebar_convert_tip: &'static str,
    pub sidebar_copy_only: &'static str,
    pub sidebar_jpeg_quality: &'static str,
    pub sidebar_max_size: &'static str,
    pub sidebar_video_preset: &'static str,
    pub sidebar_preset_browse_tip: &'static str,
    pub sidebar_copy_note: &'static str,
    pub sidebar_options: &'static str,
    pub sidebar_flatten: &'static str,
    pub sidebar_flatten_hint: &'static str,
    pub sidebar_flatten_tip: &'static str,
    pub sidebar_rename: &'static str,
    pub sidebar_rename_tip: &'static str,
    pub sidebar_keep_date: &'static str,
    pub sidebar_keep_date_tip: &'static str,
    pub sidebar_keep_date_disabled_tip: &'static str,
    pub sidebar_auto_start: &'static str,
    pub sidebar_auto_start_tip: &'static str,
    pub sidebar_passwords: &'static str,
    pub sidebar_manage: &'static str,
    pub quick_parallel_tip: &'static str,
    pub quick_sound_on: &'static str,
    pub quick_sound_off: &'static str,
    pub quick_sound_tip: &'static str,
    pub quick_shutdown_off: &'static str,
    pub quick_shutdown_scheduled: &'static str,
    pub quick_shutdown_tip: &'static str,

    // Workspace toolbar & states
    pub tab_all: &'static str,
    pub tab_all_archives: &'static str,
    pub tab_images: &'static str,
    pub tab_videos: &'static str,
    pub tab_failed: &'static str,
    pub queue_empty: &'static str,
    pub filter_folders_hint: &'static str,
    pub inv_title: &'static str,
    pub inv_archives_banner_action: &'static str,
    pub inv_media_inside_archives: &'static str,
    pub inv_others_action: &'static str,
    pub inv_others_detail: &'static str,
    pub inv_others_confirm: &'static str,
    pub inv_others_cancel: &'static str,
    pub inv_list_all: &'static str,
    pub inv_list_all_tip: &'static str,
    pub inv_listing_stop: &'static str,
    pub arc_waiting: &'static str,
    pub arc_password_required: &'static str,
    pub arc_manage_passwords: &'static str,
    pub arc_corrupt: &'static str,
    pub arc_tool_missing: &'static str,
    pub arc_not_listed: &'static str,
    pub arc_inner_tar: &'static str,
    pub arc_encrypted_tip: &'static str,
    pub move_title: &'static str,
    pub move_stop: &'static str,
    pub move_stopping: &'static str,
    pub move_stop_tip: &'static str,
    pub move_into_input_title: &'static str,
    pub move_into_input_stop_tip: &'static str,
    pub move_badge: &'static str,
    pub drop_overlay: &'static str,
    pub drop_title: &'static str,
    pub drop_folder_subtitle: &'static str,
    pub drop_from_explorer: &'static str,
    pub drop_kind_folder: &'static str,
    pub drop_use_input: &'static str,
    pub drop_use_output: &'static str,
    pub drop_move_into_input: &'static str,
    pub drop_move_tip: &'static str,
    pub drop_needs_input: &'static str,
    pub drop_move_wait: &'static str,
    pub drop_queue_open: &'static str,
    pub drop_checking: &'static str,
    pub drop_not_copied: &'static str,
    pub drop_no_undo: &'static str,
    pub drop_nothing_replaced: &'static str,
    pub drop_cross_volume_title: &'static str,
    pub drop_cross_volume: &'static str,
    pub drop_collision: &'static str,
    pub drop_confirm_move: &'static str,
    pub idle_title: &'static str,
    pub idle_desc: &'static str,
    pub missing_source_title: &'static str,
    pub missing_source_desc: &'static str,
    pub folders_unset_title: &'static str,
    pub folders_unset_desc: &'static str,
    pub scan_input: &'static str,
    pub show_current: &'static str,
    pub show_current_tip: &'static str,
    pub view_errors: &'static str,
    pub all_folders: &'static str,
    pub all_archives: &'static str,
    pub click_file_hint: &'static str,
    pub no_files_in_view: &'static str,
    pub no_folders_in_view: &'static str,
    pub no_archives_in_view: &'static str,
    pub file_details_heading: &'static str,
    pub select_file_hint: &'static str,
    pub add_password_quick: &'static str,
    pub group_retry_tip: &'static str,
    pub group_retry_archive_tip: &'static str,
    pub group_retry_wait_tip: &'static str,
    pub group_open_output_tip: &'static str,

    // Bottom action bar & buttons
    pub restore_queue: &'static str,
    pub rescan: &'static str,
    pub extract_archives: &'static str,
    pub start_batch: &'static str,
    pub pause: &'static str,
    pub resume: &'static str,
    pub pausing: &'static str,
    pub force_stop: &'static str,
    pub edit_setup: &'static str,
    pub retry_failed: &'static str,
    pub setup_tools: &'static str,
    pub open_output_tip: &'static str,

    // Footer status titles & details
    pub status_extracting_title: &'static str,
    pub status_extracting_detail: &'static str,
    pub status_paused_extract_title: &'static str,
    pub status_paused_extract_detail: &'static str,
    pub status_ready_title: &'static str,
    pub status_ready_detail: &'static str,
    pub status_finished_title: &'static str,
    pub status_finished_detail: &'static str,
    pub status_not_setup_detail: &'static str,
    pub status_failed_archives_extract_only: &'static str,
    pub status_failed_archives_detail: &'static str,
    pub status_finalizing_title: &'static str,
    pub status_finalizing_detail: &'static str,
    pub status_running_title: &'static str,
    pub status_running_detail: &'static str,
    pub status_paused_title: &'static str,
    pub status_paused_detail: &'static str,
    pub status_inv_archives_title: &'static str,
    pub status_inv_archives_detail: &'static str,
    pub status_inv_scanned_title: &'static str,
    pub status_inv_scanned_detail: &'static str,
    pub status_ready_scan_title: &'static str,
    pub status_ready_scan_detail: &'static str,
    pub status_unset_title: &'static str,
    pub status_unset_detail: &'static str,

    // Settings Modal (JetBrains style)
    pub settings_title: &'static str,
    pub settings_search_hint: &'static str,
    pub settings_reset: &'static str,
    pub settings_close: &'static str,
    pub cat_general: &'static str,
    pub cat_paths: &'static str,
    pub cat_conversion: &'static str,
    pub cat_archives: &'static str,
    pub cat_power: &'static str,
    pub cat_tools: &'static str,
    pub cat_about: &'static str,

    pub general_sub: &'static str,
    pub general_lang_group: &'static str,
    pub general_lang_label: &'static str,
    pub general_lang_hint: &'static str,
    pub general_title_toggle: &'static str,
    pub general_title_hint: &'static str,
    pub general_title_preview: &'static str,
    pub general_behavior_group: &'static str,
    pub general_confirm_stop: &'static str,
    pub general_open_output: &'static str,
    pub general_keep_awake: &'static str,
    pub general_keep_awake_hint: &'static str,

    pub paths_sub: &'static str,
    pub paths_folders_group: &'static str,
    pub paths_locked_note: &'static str,
    pub paths_temp_group: &'static str,
    pub paths_temp_desc: &'static str,
    pub paths_data_label: &'static str,
    pub paths_open_data: &'static str,

    pub conv_sub: &'static str,
    pub conv_mode_label: &'static str,
    pub conv_mode_convert: &'static str,
    pub conv_mode_copy: &'static str,
    pub conv_defaults_group: &'static str,
    pub conv_org_group: &'static str,

    pub arch_sub: &'static str,
    pub arch_vault_path: &'static str,
    pub arch_add_btn: &'static str,
    pub arch_remove_tip: &'static str,
    pub arch_empty_vault: &'static str,
    pub arch_vault_hint: &'static str,

    pub power_sub: &'static str,
    pub power_parallel_group: &'static str,
    pub power_parallel_hint: &'static str,
    pub power_sound_group: &'static str,
    pub power_play_sound: &'static str,
    pub power_repeat: &'static str,
    pub power_repeat_suffix: &'static str,
    pub power_test_sound: &'static str,
    pub power_shutdown_group: &'static str,
    pub power_shutdown_enable: &'static str,
    pub power_shutdown_delay: &'static str,
    pub power_shutdown_suffix: &'static str,
    pub power_shutdown_scheduled: &'static str,

    pub tools_sub: &'static str,
    pub tools_setup_btn: &'static str,
    pub tools_recheck_btn: &'static str,
    pub tools_diag_group: &'static str,
    pub tools_open_logs: &'static str,

    pub about_sub: &'static str,
    pub about_tagline: &'static str,
    pub about_version: &'static str,
    pub about_author: &'static str,
    pub about_repo: &'static str,
    pub about_license: &'static str,
    pub about_runtime: &'static str,
    pub about_updates_group: &'static str,
    pub about_check_updates: &'static str,
    pub about_checking: &'static str,
    pub about_up_to_date: &'static str,
    pub about_auto_check: &'static str,
    pub about_notices: &'static str,
}

pub(super) const EN: Strings = Strings {
    toggle_sidebar_tip: "Toggle setup sidebar",
    step_setup: "1. Setup",
    step_review: "2. Review",
    step_process: "3. Process",
    top_tools: "Tools",
    top_tools_tip_ok: "HandBrakeCLI and 7-Zip status",
    top_tools_tip_warn: "A conversion tool needs attention",
    top_logs: "Logs",
    top_logs_tip: "Open diagnostic logs folder",
    top_settings: "Settings",
    top_settings_tip: "Open Settings (preferences, vault, tools, about)",

    sidebar_locked: "Setup locked while queue is active.",
    sidebar_folders: "FOLDERS",
    sidebar_archived_short: "Archived",
    sidebar_archived_tip: "Show or hide Archived originals folder",
    sidebar_source: "Source",
    sidebar_destination: "Destination",
    sidebar_archived_originals: "Archived originals",
    sidebar_browse_tip: "Browse folder",
    sidebar_open_tip: "Open in File Explorer",
    sidebar_missing_folder_tip: "This folder does not exist yet.",
    sidebar_conversion: "CONVERSION",
    sidebar_convert_tip: "Convert images to JPEG and videos to MP4. Turn off to copy all files unchanged.",
    sidebar_copy_only: "Copy only",
    sidebar_jpeg_quality: "JPEG quality",
    sidebar_max_size: "Max size",
    sidebar_video_preset: "Video preset",
    sidebar_preset_browse_tip: "Browse custom HandBrake preset JSON",
    sidebar_copy_note: "Copy mode active — all files are copied unchanged without HandBrake.",
    sidebar_options: "OPTIONS & ARCHIVES",
    sidebar_flatten: "Flatten child folders",
    sidebar_flatten_hint: "per album",
    sidebar_flatten_tip: "Keep each parent album and flatten child folders inside that album.",
    sidebar_rename: "Rename by album",
    sidebar_rename_tip: "Use the album name and a counter starting at 1 for each parent. Root files keep their names.",
    sidebar_keep_date: "Keep original date",
    sidebar_keep_date_tip: "Give each published file the modified time of its source file. Videos keep their recording date either way.",
    sidebar_keep_date_disabled_tip: "Copied files always keep their source's modified time.",
    sidebar_auto_start: "Auto-start after extract",
    sidebar_auto_start_tip: "Start conversion automatically once archive extraction finishes without errors.",
    sidebar_passwords: "Archive passwords",
    sidebar_manage: "Manage ›",
    quick_parallel_tip: "Parallel image & copy workers (click to cycle Auto / 2× / 4× / 8×)",
    quick_sound_on: "Sound",
    quick_sound_off: "Muted",
    quick_sound_tip: "Toggle completion sound",
    quick_shutdown_off: "Off",
    quick_shutdown_scheduled: "Sched",
    quick_shutdown_tip: "Toggle Windows auto-shutdown when batch finishes",

    tab_all: "All",
    tab_all_archives: "All archives",
    tab_images: "Images",
    tab_videos: "Videos",
    tab_failed: "Failed",
    queue_empty: "Queue empty",
    filter_folders_hint: "Filter folders…",
    inv_title: "Input Inventory",
    inv_archives_banner_action: "Extract archives",
    inv_media_inside_archives: "Media inside archives will be counted after extraction.",
    inv_others_action: "Move to Archived originals",
    inv_others_detail: "They stay in Input unless you move them. Nothing in Archived originals is replaced.",
    inv_others_confirm: "Move files",
    inv_others_cancel: "Cancel",
    inv_list_all: "List all archives",
    inv_list_all_tip: "Show what each archive holds without extracting it. 7-Zip lists one archive at a time; encrypted archives try the vault passwords.",
    inv_listing_stop: "Stop",
    arc_waiting: "Waiting",
    arc_password_required: "Password required",
    arc_manage_passwords: "Manage passwords",
    arc_corrupt: "Corrupt or unsupported",
    arc_tool_missing: "7-Zip not set up",
    arc_not_listed: "Could not be listed",
    arc_inner_tar: "Holds a .tar — its files appear after extraction",
    arc_encrypted_tip: "Encrypted in the archive",
    move_title: "Moving files to Archived originals",
    move_stop: "Stop",
    move_stopping: "Stopping…",
    move_stop_tip: "Stop after the file being moved now. The other files stay in Input.",
    move_into_input_title: "Moving files into Input",
    move_into_input_stop_tip: "Stop after the file being moved now. The other files stay where they are.",
    move_badge: "MOVE",
    drop_overlay: "Drop files or folders to move them into Input, or a folder to use as Input or Output",
    drop_title: "Use this folder as",
    drop_folder_subtitle: "Fill the Input or Output field with it, or move it into Input.",
    drop_from_explorer: "Dropped from Explorer",
    drop_kind_folder: "folder",
    drop_use_input: "Input",
    drop_use_output: "Output",
    drop_move_into_input: "Move into Input",
    drop_move_tip: "Move (not copy) the dropped items into Input under their own names. You confirm once they are counted.",
    drop_needs_input: "Set Input to an existing folder before moving files into it.",
    drop_move_wait: "Wait until the current move has ended.",
    drop_queue_open: "Files move into Input only while no queue is open. Close the queue first.",
    drop_checking: "Counting the dropped items…",
    drop_not_copied: "Moved, not copied.",
    drop_no_undo: "Cannot be undone.",
    drop_nothing_replaced: "Nothing in Input is replaced.",
    drop_cross_volume_title: "Other drive",
    drop_cross_volume: "Each file is copied, checked, then deleted at its source; large videos take a while.",
    drop_collision: "Input already has this name",
    drop_confirm_move: "Move",
    idle_title: "Ready to scan source folder",
    idle_desc: "Scan Input to preview archives, album folders, and media counts before processing.",
    missing_source_title: "Source folder not found",
    missing_source_desc: "Pick an existing Source folder in the setup panel on the left.",
    folders_unset_title: "Choose your folders",
    folders_unset_desc: "Set Source and Destination folders on the left to begin.",
    scan_input: "Scan input",
    show_current: "Show current",
    show_current_tip: "Jump to the currently active file in the queue",
    view_errors: "View errors",
    all_folders: "All folders",
    all_archives: "Archives",
    click_file_hint: "Click a file for details",
    no_files_in_view: "No files in this view.",
    no_folders_in_view: "No folders match this view.",
    no_archives_in_view: "No archives in this view.",
    file_details_heading: "FILE DETAILS",
    select_file_hint: "Select a file to inspect its destination or error details.",
    add_password_quick: "Add password",
    group_retry_tip: "Queue the failed files of this folder again. Failures in other folders stay as they are.",
    group_retry_archive_tip: "Extract this archive again, without a password and then with each vault password, and queue its failed files again. Failures in other folders stay as they are.",
    group_retry_wait_tip: "Pause the batch to retry the failures of this folder.",
    group_open_output_tip: "Open the folder these files go to",

    restore_queue: "Restore queue",
    rescan: "Rescan",
    extract_archives: "Extract archives",
    start_batch: "Start batch",
    pause: "Pause",
    resume: "Resume",
    pausing: "Pausing…",
    force_stop: "⏹ Force stop",
    edit_setup: "✏ Edit setup",
    retry_failed: "↻ Retry failed",
    setup_tools: "🛠 Set up tools",
    open_output_tip: "Open output folder",

    status_extracting_title: "Extracting archives",
    status_extracting_detail: "Pause waits for the current archive to finish.",
    status_paused_extract_title: "Extraction paused",
    status_paused_extract_detail: "Resume to extract remaining archives, or edit setup.",
    status_ready_title: "Review queue",
    status_ready_detail: "Check destinations, then start your batch.",
    status_finished_title: "Batch finished",
    status_finished_detail: "Review results above. Failed jobs can be retried.",
    status_not_setup_detail: "Some files need a missing tool. Set up tools, then Retry failed.",
    status_failed_archives_extract_only: "Resolve archive errors, then Retry failed before starting batch.",
    status_failed_archives_detail: "Some archives failed. Add passwords in Settings › Archives, then Retry failed.",
    status_finalizing_title: "Finalizing output",
    status_finalizing_detail: "Publishing converted files and cleaning temporary data.",
    status_running_title: "Batch running",
    status_running_detail: "Pause finishes active files first; Force stop discards them.",
    status_paused_title: "Queue paused",
    status_paused_detail: "Resume from next pending file, or edit setup.",
    status_inv_archives_title: "Archives need extraction",
    status_inv_archives_detail: "Extract archives to Input before starting the batch.",
    status_inv_scanned_title: "Input scanned",
    status_inv_scanned_detail: "Start batch when Output folder and settings are ready.",
    status_ready_scan_title: "Ready to scan",
    status_ready_scan_detail: "Source and destination folders are set.",
    status_unset_title: "Ready when you are",
    status_unset_detail: "Choose folders on the left, then scan to preview.",

    settings_title: "Settings",
    settings_search_hint: "Search settings…",
    settings_reset: "Reset defaults",
    settings_close: "Close",
    cat_general: "General",
    cat_paths: "Paths & Storage",
    cat_conversion: "Conversion Defaults",
    cat_archives: "Archives & Vault",
    cat_power: "Performance & Power",
    cat_tools: "Tools & Diagnostics",
    cat_about: "About",

    general_sub: "Language, window title progress display, and session behavior.",
    general_lang_group: "LANGUAGE & INTERFACE",
    general_lang_label: "Display language",
    general_lang_hint: "Applies immediately across the entire application.",
    general_title_toggle: "Show progress % & ETA in window title",
    general_title_hint: "Shows live percentage and ETA in the Windows titlebar & taskbar while running.",
    general_title_preview: "Preview",
    general_behavior_group: "BEHAVIOR",
    general_confirm_stop: "Ask confirmation before Force stop",
    general_open_output: "Open Destination folder when batch finishes",
    general_keep_awake: "Keep the PC awake while a batch runs",
    general_keep_awake_hint: "Stops Windows from sleeping mid-batch. The screen can still turn off.",

    paths_sub: "Batch folders and workspace data locations.",
    paths_folders_group: "BATCH FOLDERS",
    paths_locked_note: "Pause and choose Edit setup to change batch folders while a queue is active.",
    paths_temp_group: "WORKSPACE & DATA",
    paths_temp_desc: "Converted files stage in .batch-mover-temp beside Destination before publishing.",
    paths_data_label: "App data folder",
    paths_open_data: "Open data folder",

    conv_sub: "Media conversion quality, size limits, preset, and output organization.",
    conv_mode_label: "Processing mode",
    conv_mode_convert: "Convert media (JPG / MP4)",
    conv_mode_copy: "Copy files unchanged",
    conv_defaults_group: "MEDIA CONVERSION",
    conv_org_group: "OUTPUT ORGANIZATION",

    arch_sub: "Archive extraction workflow and encrypted archive password vault.",
    arch_vault_path: "Password vault file (JSON)",
    arch_add_btn: "➕ Add password",
    arch_remove_tip: "Remove password from vault",
    arch_empty_vault: "No passwords yet. Encrypted archives fail as Password required.",
    arch_vault_hint: "Tried in order after empty password. Editable anytime (even while running), then Retry failed.",

    power_sub: "Worker concurrency, completion audio, and Windows auto-shutdown.",
    power_parallel_group: "CONCURRENCY",
    power_parallel_hint: "Editable anytime. Auto adjusts to CPU cores; videos encode sequentially via HandBrake.",
    power_sound_group: "COMPLETION SOUND",
    power_play_sound: "Play sound when batch finishes",
    power_repeat: "Repeat",
    power_repeat_suffix: " times",
    power_test_sound: "Test sound",
    power_shutdown_group: "WINDOWS AUTO-SHUTDOWN",
    power_shutdown_enable: "Shut down Windows when batch finishes",
    power_shutdown_delay: "Delay",
    power_shutdown_suffix: " min",
    power_shutdown_scheduled: "A shutdown is already scheduled. Use Cancel shutdown in the top banner to abort it.",

    tools_sub: "External binaries (HandBrakeCLI, 7-Zip) and diagnostic logs.",
    tools_setup_btn: "🛠 Set up tools…",
    tools_recheck_btn: "Re-check tools",
    tools_diag_group: "DIAGNOSTICS",
    tools_open_logs: "Open logs folder",

    about_sub: "Application version, author, repository, and update check.",
    about_tagline: "Native Windows desktop app for batch organizing, renaming, extracting, and converting media.",
    about_version: "Version",
    about_author: "Author",
    about_repo: "Repository",
    about_license: "License",
    about_runtime: "Built with",
    about_updates_group: "UPDATES",
    about_check_updates: "Check for updates",
    about_checking: "Checking for updates…",
    about_up_to_date: "You are up to date",
    about_auto_check: "Check for updates automatically on startup (placeholder)",
    about_notices: "Third-party components: HandBrakeCLI (GPL), 7-Zip (LGPL/BSD), eframe/egui, zune-jpeg, fast_image_resize.",
};

pub(super) const ID: Strings = Strings {
    toggle_sidebar_tip: "Lipat / buka panel setup",
    step_setup: "1. Setup",
    step_review: "2. Tinjau",
    step_process: "3. Proses",
    top_tools: "Tools",
    top_tools_tip_ok: "Status HandBrakeCLI dan 7-Zip",
    top_tools_tip_warn: "Ada tool konversi yang perlu diatur",
    top_logs: "Logs",
    top_logs_tip: "Buka folder log diagnostik",
    top_settings: "Settings",
    top_settings_tip: "Buka Pengaturan (bahasa, vault, tools, tentang)",

    sidebar_locked: "Setup terkunci selama antrean aktif.",
    sidebar_folders: "FOLDER",
    sidebar_archived_short: "Arsip",
    sidebar_archived_tip: "Tampilkan atau sembunyikan folder arsip asli",
    sidebar_source: "Sumber",
    sidebar_destination: "Tujuan",
    sidebar_archived_originals: "Arsip asli",
    sidebar_browse_tip: "Pilih folder",
    sidebar_open_tip: "Buka di File Explorer",
    sidebar_missing_folder_tip: "Folder ini belum ada.",
    sidebar_conversion: "KONVERSI",
    sidebar_convert_tip: "Konversi gambar ke JPEG dan video ke MP4. Matikan untuk menyalin semua file apa adanya.",
    sidebar_copy_only: "Salin saja",
    sidebar_jpeg_quality: "Kualitas JPEG",
    sidebar_max_size: "Ukuran maks",
    sidebar_video_preset: "Preset video",
    sidebar_preset_browse_tip: "Pilih file preset HandBrake JSON lain",
    sidebar_copy_note: "Mode salin aktif — semua file disalin apa adanya tanpa HandBrake.",
    sidebar_options: "OPSI & ARSIP",
    sidebar_flatten: "Ratakan subfolder",
    sidebar_flatten_hint: "per album",
    sidebar_flatten_tip: "Pertahankan folder album induk dan ratakan subfolder di dalamnya.",
    sidebar_rename: "Ubah nama per album",
    sidebar_rename_tip: "Gunakan nama album + nomor urut mulai 1 per album induk. File di root tetap pakai nama asli.",
    sidebar_keep_date: "Pertahankan tanggal asli",
    sidebar_keep_date_tip: "Terapkan waktu modifikasi file sumber ke hasil konversi. Video tetap menyimpan tanggal rekamannya.",
    sidebar_keep_date_disabled_tip: "File yang disalin selalu mempertahankan tanggal modifikasi aslinya.",
    sidebar_auto_start: "Mulai otomatis usai ekstrak",
    sidebar_auto_start_tip: "Otomatis mulai konversi setelah ekstraksi arsip selesai tanpa error.",
    sidebar_passwords: "Password arsip",
    sidebar_manage: "Kelola ›",
    quick_parallel_tip: "Worker paralel gambar & salin (klik untuk ganti Auto / 2× / 4× / 8×)",
    quick_sound_on: "Suara",
    quick_sound_off: "Senyap",
    quick_sound_tip: "Aktif/matikan suara selesai",
    quick_shutdown_off: "Mati",
    quick_shutdown_scheduled: "Jadwal",
    quick_shutdown_tip: "Aktif/matikan auto-shutdown Windows setelah batch selesai",

    tab_all: "Semua",
    tab_all_archives: "Semua arsip",
    tab_images: "Gambar",
    tab_videos: "Video",
    tab_failed: "Gagal",
    queue_empty: "Antrean kosong",
    filter_folders_hint: "Cari folder…",
    inv_title: "Inventaris Input",
    inv_archives_banner_action: "Ekstrak arsip",
    inv_media_inside_archives: "Media di dalam arsip akan dihitung setelah diekstrak.",
    inv_others_action: "Pindahkan ke Archived originals",
    inv_others_detail: "File tetap di Input kecuali Anda memindahkannya. Tidak ada file di Archived originals yang ditimpa.",
    inv_others_confirm: "Pindahkan file",
    inv_others_cancel: "Batal",
    inv_list_all: "Lihat isi semua arsip",
    inv_list_all_tip: "Tampilkan isi tiap arsip tanpa mengekstraknya. 7-Zip membaca satu arsip demi satu; arsip terenkripsi dicoba dengan password di vault.",
    inv_listing_stop: "Hentikan",
    arc_waiting: "Menunggu",
    arc_password_required: "Perlu password",
    arc_manage_passwords: "Kelola password",
    arc_corrupt: "Rusak atau tidak didukung",
    arc_tool_missing: "7-Zip belum disiapkan",
    arc_not_listed: "Isinya tidak bisa dibaca",
    arc_inner_tar: "Berisi .tar — isinya tampil setelah diekstrak",
    arc_encrypted_tip: "Terenkripsi di dalam arsip",
    move_title: "Memindahkan file ke Archived originals",
    move_stop: "Hentikan",
    move_stopping: "Menghentikan…",
    move_stop_tip: "Berhenti setelah file yang sedang dipindahkan selesai. File lainnya tetap di Input.",
    move_into_input_title: "Memindahkan file ke Input",
    move_into_input_stop_tip: "Berhenti setelah file yang sedang dipindahkan selesai. File lainnya tetap di tempat semula.",
    move_badge: "PINDAH",
    drop_overlay: "Lepaskan file atau folder untuk dipindahkan ke Input, atau satu folder untuk dijadikan Input atau Output",
    drop_title: "Jadikan folder ini sebagai",
    drop_folder_subtitle: "Isi kolom Input atau Output dengan folder ini, atau pindahkan ke Input.",
    drop_from_explorer: "Dilepas dari Explorer",
    drop_kind_folder: "folder",
    drop_use_input: "Input",
    drop_use_output: "Output",
    drop_move_into_input: "Pindahkan ke Input",
    drop_move_tip: "Pindahkan (bukan salin) item yang dilepas ke Input dengan nama aslinya. Anda mengonfirmasi setelah item selesai dihitung.",
    drop_needs_input: "Atur Input ke folder yang sudah ada sebelum memindahkan file ke sana.",
    drop_move_wait: "Tunggu sampai pemindahan yang sedang berjalan selesai.",
    drop_queue_open: "File hanya bisa dipindahkan ke Input saat tidak ada antrean yang terbuka. Tutup antrean terlebih dahulu.",
    drop_checking: "Menghitung item yang dilepas…",
    drop_not_copied: "Dipindahkan, bukan disalin.",
    drop_no_undo: "Tidak bisa dibatalkan.",
    drop_nothing_replaced: "Tidak ada file di Input yang ditimpa.",
    drop_cross_volume_title: "Drive lain",
    drop_cross_volume: "Setiap file disalin, diperiksa, lalu dihapus dari asalnya; video besar butuh waktu lebih lama.",
    drop_collision: "Nama ini sudah ada di Input",
    drop_confirm_move: "Pindahkan",
    idle_title: "Siap memindai folder sumber",
    idle_desc: "Pindai Input untuk meninjau arsip, folder album, dan jumlah media sebelum diproses.",
    missing_source_title: "Folder sumber tidak ditemukan",
    missing_source_desc: "Pilih folder Sumber yang valid di panel kiri.",
    folders_unset_title: "Pilih folder Anda",
    folders_unset_desc: "Tentukan folder Sumber dan Tujuan di sebelah kiri untuk memulai.",
    scan_input: "Scan input",
    show_current: "Lihat aktif",
    show_current_tip: "Lompat ke file yang sedang diproses di antrean",
    view_errors: "Lihat error",
    all_folders: "Semua folder",
    all_archives: "Arsip",
    click_file_hint: "Klik file untuk detail",
    no_files_in_view: "Tidak ada file pada tampilan ini.",
    no_folders_in_view: "Tidak ada folder pada tampilan ini.",
    no_archives_in_view: "Tidak ada arsip pada tampilan ini.",
    file_details_heading: "DETAIL FILE",
    select_file_hint: "Pilih file untuk melihat tujuan lengkap atau detail error.",
    add_password_quick: "Tambah password",
    group_retry_tip: "Antrekan ulang file yang gagal di folder ini. Kegagalan di folder lain tidak berubah.",
    group_retry_archive_tip: "Ekstrak ulang arsip ini, tanpa password lalu dengan setiap password di vault, dan antrekan ulang file-nya yang gagal. Kegagalan di folder lain tidak berubah.",
    group_retry_wait_tip: "Jeda batch untuk mengulang kegagalan di folder ini.",
    group_open_output_tip: "Buka folder tujuan file-file ini",

    restore_queue: "Pulihkan antrean",
    rescan: "Scan ulang",
    extract_archives: "Ekstrak arsip",
    start_batch: "Mulai batch",
    pause: "Jeda",
    resume: "Lanjutkan",
    pausing: "Menjeda…",
    force_stop: "⏹ Paksa berhenti",
    edit_setup: "✏ Ubah setup",
    retry_failed: "↻ Ulangi gagal",
    setup_tools: "🛠 Atur tools",
    open_output_tip: "Buka folder output",

    status_extracting_title: "Mengekstrak arsip",
    status_extracting_detail: "Jeda menunggu arsip yang sedang berjalan selesai.",
    status_paused_extract_title: "Ekstraksi dijeda",
    status_paused_extract_detail: "Lanjutkan ekstraksi arsip tersisa, atau ubah setup.",
    status_ready_title: "Tinjau antrean",
    status_ready_detail: "Periksa tujuan file, lalu mulai batch.",
    status_finished_title: "Batch selesai",
    status_finished_detail: "Tinjau hasil di atas. Item gagal dapat diulang.",
    status_not_setup_detail: "Beberapa file butuh tool yang belum siap. Atur tools, lalu Ulangi gagal.",
    status_failed_archives_extract_only: "Selesaikan error arsip, lalu Ulangi gagal sebelum memulai batch.",
    status_failed_archives_detail: "Ada arsip gagal. Tambah password di Settings › Arsip, lalu Ulangi gagal.",
    status_finalizing_title: "Menyelesaikan output",
    status_finalizing_detail: "Mempublikasikan file hasil dan membersihkan data sementara.",
    status_running_title: "Batch berjalan",
    status_running_detail: "Jeda menyelesaikan file aktif dulu; Paksa berhenti membuangnya.",
    status_paused_title: "Antrean dijeda",
    status_paused_detail: "Lanjutkan dari file berikutnya, atau ubah setup.",
    status_inv_archives_title: "Arsip perlu diekstrak",
    status_inv_archives_detail: "Ekstrak arsip ke Input sebelum memulai batch.",
    status_inv_scanned_title: "Input selesai dipindai",
    status_inv_scanned_detail: "Mulai batch bila folder Output dan pengaturan sudah sesuai.",
    status_ready_scan_title: "Siap memindai",
    status_ready_scan_detail: "Folder sumber dan tujuan sudah siap.",
    status_unset_title: "Siap memulai",
    status_unset_detail: "Pilih folder di kiri, lalu pindai untuk pratinjau.",

    settings_title: "Pengaturan",
    settings_search_hint: "Cari pengaturan…",
    settings_reset: "Reset bawaan",
    settings_close: "Tutup",
    cat_general: "Umum",
    cat_paths: "Path & Penyimpanan",
    cat_conversion: "Default Konversi",
    cat_archives: "Arsip & Vault",
    cat_power: "Performa & Daya",
    cat_tools: "Tools & Diagnostik",
    cat_about: "Tentang",

    general_sub: "Bahasa tampilan, progres pada judul jendela, dan perilaku sesi.",
    general_lang_group: "BAHASA & ANTARMUKA",
    general_lang_label: "Bahasa tampilan",
    general_lang_hint: "Langsung berlaku di seluruh tampilan aplikasi.",
    general_title_toggle: "Tampilkan progres % & ETA di judul jendela",
    general_title_hint: "Menampilkan persentase dan ETA di titlebar & taskbar Windows saat berjalan.",
    general_title_preview: "Pratinjau",
    general_behavior_group: "PERILAKU",
    general_confirm_stop: "Minta konfirmasi sebelum Paksa berhenti",
    general_open_output: "Buka folder Tujuan otomatis saat batch selesai",
    general_keep_awake: "Cegah PC sleep selama batch berjalan",
    general_keep_awake_hint: "Windows tidak masuk sleep di tengah batch. Layar tetap boleh mati.",

    paths_sub: "Folder batch dan lokasi workspace data aplikasi.",
    paths_folders_group: "FOLDER BATCH",
    paths_locked_note: "Jeda lalu pilih Ubah setup untuk mengganti folder selama antrean aktif.",
    paths_temp_group: "WORKSPACE & DATA",
    paths_temp_desc: "Hasil konversi disimpan sementara di .batch-mover-temp sebelah Tujuan sebelum dipublikasikan.",
    paths_data_label: "Folder data aplikasi",
    paths_open_data: "Buka folder data",

    conv_sub: "Kualitas konversi media, batas ukuran, preset, dan organisasi output.",
    conv_mode_label: "Mode pemrosesan",
    conv_mode_convert: "Konversi media (JPG / MP4)",
    conv_mode_copy: "Salin file apa adanya",
    conv_defaults_group: "KONVERSI MEDIA",
    conv_org_group: "ORGANISASI OUTPUT",

    arch_sub: "Alur ekstraksi arsip dan brankas password arsip terenkripsi.",
    arch_vault_path: "File brankas password (JSON)",
    arch_add_btn: "➕ Tambah password",
    arch_remove_tip: "Hapus password dari vault",
    arch_empty_vault: "Belum ada password. Arsip terenkripsi akan gagal sebagai Password required.",
    arch_vault_hint: "Dicoba berurutan setelah tanpa password. Bisa diubah kapan saja, lalu klik Ulangi gagal.",

    power_sub: "Paralelisme worker, suara selesai, dan auto-shutdown Windows.",
    power_parallel_group: "PARALELISME",
    power_parallel_hint: "Dapat diubah kapan saja. Auto menyesuaikan core CPU; video berjalan berurutan via HandBrake.",
    power_sound_group: "SUARA SELESAI",
    power_play_sound: "Putar suara saat batch selesai",
    power_repeat: "Ulangi",
    power_repeat_suffix: " kali",
    power_test_sound: "Tes suara",
    power_shutdown_group: "AUTO-SHUTDOWN WINDOWS",
    power_shutdown_enable: "Matikan Windows saat batch selesai",
    power_shutdown_delay: "Jeda",
    power_shutdown_suffix: " mnt",
    power_shutdown_scheduled: "Shutdown sudah terjadwal. Gunakan Batalkan shutdown di banner atas untuk membatalkannya.",

    tools_sub: "Biner eksternal (HandBrakeCLI, 7-Zip) dan log diagnostik.",
    tools_setup_btn: "🛠 Atur tools…",
    tools_recheck_btn: "Periksa ulang tools",
    tools_diag_group: "DIAGNOSTIK",
    tools_open_logs: "Buka folder log",

    about_sub: "Versi aplikasi, pembuat, repositori, dan pemeriksaan pembaruan.",
    about_tagline: "Aplikasi desktop Windows native untuk merapikan, menamai ulang, mengekstrak, dan mengonversi media secara massal.",
    about_version: "Versi",
    about_author: "Pembuat",
    about_repo: "Repositori",
    about_license: "Lisensi",
    about_runtime: "Dibangun dengan",
    about_updates_group: "PEMBARUAN",
    about_check_updates: "Cek pembaruan",
    about_checking: "Memeriksa pembaruan…",
    about_up_to_date: "Sudah versi terbaru",
    about_auto_check: "Periksa pembaruan otomatis saat aplikasi dibuka (placeholder)",
    about_notices: "Komponen pihak ketiga: HandBrakeCLI (GPL), 7-Zip (LGPL/BSD), eframe/egui, zune-jpeg, fast_image_resize.",
};

pub(super) fn tr(lang: Language) -> &'static Strings {
    match lang {
        Language::En => &EN,
        Language::Id => &ID,
    }
}

pub(super) fn archives_found_title(lang: Language, count: usize) -> String {
    match lang {
        Language::En => format!(
            "Batch Mover — {count} archive{} found",
            if count == 1 { "" } else { "s" }
        ),
        Language::Id => format!("Batch Mover — {count} arsip ditemukan"),
    }
}

pub(super) fn paused_title(lang: Language, pct: u32) -> String {
    match lang {
        Language::En => format!("Paused ({pct}%) — Batch Mover"),
        Language::Id => format!("Dijeda ({pct}%) — Batch Mover"),
    }
}

pub(super) fn finalizing_title(lang: Language) -> &'static str {
    match lang {
        Language::En => "Finalizing… — Batch Mover",
        Language::Id => "Menyelesaikan… — Batch Mover",
    }
}

pub(super) fn finished_title(lang: Language, completed: usize, failed: usize) -> String {
    match (lang, failed > 0) {
        (Language::En, true) => format!("Done ({completed} ok, {failed} failed) — Batch Mover"),
        (Language::En, false) => format!("Done ({completed} files) — Batch Mover"),
        (Language::Id, true) => format!("Selesai ({completed} ok, {failed} gagal) — Batch Mover"),
        (Language::Id, false) => format!("Selesai ({completed} file) — Batch Mover"),
    }
}

pub(super) fn running_title(pct: u32, eta: Option<&str>) -> String {
    match eta {
        Some(eta) => format!("{pct}% · ETA {eta} — Batch Mover"),
        None => format!("{pct}% — Batch Mover"),
    }
}

pub(super) fn items_found(lang: Language, n: usize) -> String {
    match lang {
        Language::En => format!("{n} item{} found", if n == 1 { "" } else { "s" }),
        Language::Id => format!("{n} item ditemukan"),
    }
}

pub(super) fn archives_need_extract_banner(lang: Language, n: usize) -> String {
    match lang {
        Language::En => format!(
            "{n} archive{} found in Input — extract before starting the batch.",
            if n == 1 { "" } else { "s" }
        ),
        Language::Id => format!("{n} arsip ditemukan di Input — ekstrak sebelum memulai batch."),
    }
}

/// `1,240 files · 18.4 GB → 6.1 GB (67% smaller).` for a finished batch.
pub(super) fn finished_sizes(lang: Language, sizes: batch_mover::model::Sizes) -> String {
    let (input, output) = (
        batch_mover::archive::size(sizes.input),
        batch_mover::archive::size(sizes.output),
    );
    let percent = sizes.change_percent().map(|p| p.round() as i64);
    let change = match (lang, percent) {
        (_, None) => String::new(),
        (Language::En, Some(0)) => " (about the same size)".into(),
        (Language::En, Some(p)) if p < 0 => format!(" ({}% smaller)", -p),
        (Language::En, Some(p)) => format!(" ({p}% larger)"),
        (Language::Id, Some(0)) => " (ukurannya hampir sama)".into(),
        (Language::Id, Some(p)) if p < 0 => format!(" ({}% lebih kecil)", -p),
        (Language::Id, Some(p)) => format!(" ({p}% lebih besar)"),
    };
    let files = match (lang, sizes.files) {
        (Language::En, 1) => "1 file".to_owned(),
        (Language::En, n) => format!("{n} files"),
        (Language::Id, n) => format!("{n} file"),
    };
    format!("{files} · {input} → {output}{change}.")
}

pub(super) fn others_left_out_banner(lang: Language, n: usize, types: &str) -> String {
    match lang {
        Language::En => format!(
            "{n} file{} not image or video — left out of the batch ({types}).",
            if n == 1 { " is" } else { "s are" }
        ),
        Language::Id => {
            format!("{n} file bukan gambar atau video — tidak ikut diproses ({types}).")
        }
    }
}

pub(super) fn others_move_question(lang: Language, n: usize, archived: &str) -> String {
    match lang {
        Language::En => format!(
            "Move {n} file{} from Input to {archived}? Each keeps its folder path there.",
            if n == 1 { "" } else { "s" }
        ),
        Language::Id => format!(
            "Pindahkan {n} file dari Input ke {archived}? Struktur foldernya tetap sama di sana."
        ),
    }
}

/// `3/120 files · 1.2 GB of 4.8 GB` while files move to Archived originals.
pub(super) fn move_progress(
    lang: Language,
    done: usize,
    total: usize,
    bytes_done: u64,
    bytes_total: u64,
) -> String {
    let (moved, all) = (
        batch_mover::archive::size(bytes_done),
        batch_mover::archive::size(bytes_total),
    );
    match lang {
        Language::En => format!(
            "{done}/{total} file{} · {moved} of {all}",
            if total == 1 { "" } else { "s" }
        ),
        Language::Id => format!("{done}/{total} file · {moved} dari {all}"),
    }
}

/// The chooser's title for files or several items dropped on the window.
pub(super) fn drop_items_question(lang: Language, n: usize) -> String {
    match lang {
        Language::En => format!("Move {n} item{} into Input?", if n == 1 { "" } else { "s" }),
        Language::Id => format!("Pindahkan {n} item ke Input?"),
    }
}

/// `Move 120 files in 4 folders into Input?`, the folders left out when there are none. The
/// size is shown beside it as a badge.
pub(super) fn drop_move_question(lang: Language, files: usize, folders: usize) -> String {
    let plural = |n: usize, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
    match (lang, folders) {
        (Language::En, 0) => format!("Move {} into Input?", plural(files, "file")),
        (Language::En, _) => format!(
            "Move {} in {} into Input?",
            plural(files, "file"),
            plural(folders, "folder")
        ),
        (Language::Id, 0) => format!("Pindahkan {files} file ke Input?"),
        (Language::Id, _) => format!("Pindahkan {files} file dalam {folders} folder ke Input?"),
    }
}

/// The heading of the dropped items that will not move.
pub(super) fn drop_skipped(lang: Language, n: usize) -> String {
    match (lang, n) {
        (Language::En, 1) => "1 item will be skipped".into(),
        (Language::En, n) => format!("{n} items will be skipped"),
        (Language::Id, n) => format!("{n} item akan dilewati"),
    }
}

/// What a folder of the inventory tree holds, all levels below it:
/// `102 images · 0 videos · 842.3 MB`, archive and other files only when there are some.
pub(super) fn folder_counts(
    lang: Language,
    images: usize,
    videos: usize,
    archives: usize,
    others: usize,
    bytes: u64,
) -> String {
    if images + videos + archives + others == 0 {
        return match lang {
            Language::En => "empty".into(),
            Language::Id => "kosong".into(),
        };
    }
    let count = |n: usize, en: &str, id: &str| match lang {
        Language::En => format!("{n} {en}{}", if n == 1 { "" } else { "s" }),
        Language::Id => format!("{n} {id}"),
    };
    let mut parts = vec![
        count(images, "image", "gambar"),
        count(videos, "video", "video"),
    ];
    if archives > 0 {
        parts.push(count(archives, "archive file", "file arsip"));
    }
    if others > 0 {
        parts.push(count(others, "other file", "file lain"));
    }
    parts.push(batch_mover::archive::size(bytes));
    parts.join(" · ")
}

/// `Listing… (attempt 2 of 7)` on an archive's row while 7-Zip lists it; the attempt only
/// when there are several (none first, then each vault password).
pub(super) fn archive_listing(lang: Language, attempt: usize, total: usize) -> String {
    match (lang, total > 1) {
        (Language::En, true) => format!("Listing… (attempt {attempt} of {total})"),
        (Language::En, false) => "Listing…".into(),
        (Language::Id, true) => format!("Membaca isi… (percobaan {attempt} dari {total})"),
        (Language::Id, false) => "Membaca isi…".into(),
    }
}

/// What a listed archive holds: `48 images · 2 videos · 311.0 MB unpacked`.
pub(super) fn archive_summary(
    lang: Language,
    images: usize,
    videos: usize,
    unpacked: u64,
) -> String {
    let size = batch_mover::archive::size(unpacked);
    match lang {
        Language::En => format!(
            "{images} image{} · {videos} video{} · {size} unpacked",
            if images == 1 { "" } else { "s" },
            if videos == 1 { "" } else { "s" }
        ),
        Language::Id => format!("{images} gambar · {videos} video · {size} setelah diekstrak"),
    }
}

/// `(+50 in archives)` beside the inventory's counts and size, for the listed archives.
pub(super) fn in_archives(lang: Language, what: &str) -> String {
    match lang {
        Language::En => format!("(+{what} in archives)"),
        Language::Id => format!("(+{what} dalam arsip)"),
    }
}

/// `Listing 12/30 archives` while List all archives runs.
pub(super) fn listing_all(lang: Language, done: usize, total: usize) -> String {
    match lang {
        Language::En => format!(
            "Listing {done}/{total} archive{}",
            if total == 1 { "" } else { "s" }
        ),
        Language::Id => format!("Membaca isi {done}/{total} arsip"),
    }
}

/// After List all archives: how many need a password and how many failed otherwise;
/// `None` when all were listed.
pub(super) fn listing_failed(lang: Language, password: usize, other: usize) -> Option<String> {
    let password = match (lang, password) {
        (_, 0) => None,
        (Language::En, 1) => Some("1 archive needs a password".to_owned()),
        (Language::En, n) => Some(format!("{n} archives need a password")),
        (Language::Id, n) => Some(format!("{n} arsip perlu password")),
    };
    let other = match (lang, other, password.is_some()) {
        (_, 0, _) => None,
        (Language::En, n, true) => Some(format!("{n} could not be listed")),
        (Language::En, 1, false) => Some("1 archive could not be listed".to_owned()),
        (Language::En, n, false) => Some(format!("{n} archives could not be listed")),
        (Language::Id, n, true) => Some(format!("{n} tidak bisa dibaca")),
        (Language::Id, n, false) => Some(format!("{n} arsip tidak bisa dibaca")),
    };
    let parts: Vec<String> = password.into_iter().chain(other).collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// A later volume's row: listed with the set's first volume.
pub(super) fn archive_volume_of(lang: Language, first: &str) -> String {
    match lang {
        Language::En => format!("Volume of {first}"),
        Language::Id => format!("Volume dari {first}"),
    }
}

/// The row of a set whose first volume is missing.
pub(super) fn archive_first_missing(lang: Language, first: &str) -> String {
    match lang {
        Language::En => format!("First volume {first} is missing"),
        Language::Id => format!("Volume pertama {first} tidak ada"),
    }
}

/// The rest of a list shown in part.
pub(super) fn and_more(lang: Language, n: usize) -> String {
    match lang {
        Language::En => format!("and {n} more"),
        Language::Id => format!("dan {n} lainnya"),
    }
}

pub(super) fn groups_hint(lang: Language, n: usize, extracting: bool) -> String {
    match (lang, extracting) {
        (Language::En, true) => format!("{n} archive{}", if n == 1 { "" } else { "s" }),
        (Language::En, false) => format!(
            "{n} group{} · click a folder to inspect files",
            if n == 1 { "" } else { "s" }
        ),
        (Language::Id, true) => format!("{n} arsip"),
        (Language::Id, false) => format!("{n} grup · klik folder untuk melihat daftar file"),
    }
}

pub(super) fn done_pill(lang: Language, done: usize, total: usize) -> String {
    match lang {
        Language::En => format!("{done}/{total} done"),
        Language::Id => format!("{done}/{total} selesai"),
    }
}

pub(super) fn failed_pill(lang: Language, failed: usize) -> String {
    match lang {
        Language::En => format!("{failed} failed"),
        Language::Id => format!("{failed} gagal"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use batch_mover::model::Sizes;

    #[test]
    fn move_progress_counts_files_and_bytes() {
        assert_eq!(
            move_progress(Language::En, 3, 120, 1_200_000_000, 4_800_000_000),
            "3/120 files · 1.2 GB of 4.8 GB"
        );
        assert_eq!(
            move_progress(Language::Id, 0, 1, 0, 5),
            "0/1 file · 0 bytes dari 5 bytes"
        );
    }

    #[test]
    fn drop_move_question_names_files_and_folders() {
        assert_eq!(
            drop_move_question(Language::En, 120, 4),
            "Move 120 files in 4 folders into Input?"
        );
        assert_eq!(
            drop_move_question(Language::En, 1, 0),
            "Move 1 file into Input?"
        );
        assert_eq!(
            drop_move_question(Language::Id, 3, 1),
            "Pindahkan 3 file dalam 1 folder ke Input?"
        );
        assert_eq!(drop_skipped(Language::En, 2), "2 items will be skipped");
        assert_eq!(drop_skipped(Language::Id, 1), "1 item akan dilewati");
        assert_eq!(
            drop_items_question(Language::En, 1),
            "Move 1 item into Input?"
        );
        assert_eq!(
            drop_items_question(Language::Id, 3),
            "Pindahkan 3 item ke Input?"
        );
    }

    #[test]
    fn folder_counts_name_media_then_the_rest_and_the_size() {
        assert_eq!(
            folder_counts(Language::En, 102, 0, 0, 0, 842_300_000),
            "102 images · 0 videos · 842.3 MB"
        );
        assert_eq!(
            folder_counts(Language::En, 1, 1, 2, 1, 999),
            "1 image · 1 video · 2 archive files · 1 other file · 999 bytes"
        );
        assert_eq!(
            folder_counts(Language::Id, 3, 2, 1, 4, 2_000),
            "3 gambar · 2 video · 1 file arsip · 4 file lain · 2.0 KB"
        );
        assert_eq!(folder_counts(Language::En, 0, 0, 0, 0, 0), "empty");
        assert_eq!(folder_counts(Language::Id, 0, 0, 0, 0, 0), "kosong");
    }

    #[test]
    fn archive_listing_texts_name_the_attempt_the_contents_and_the_failures() {
        assert_eq!(
            archive_listing(Language::En, 2, 7),
            "Listing… (attempt 2 of 7)"
        );
        assert_eq!(archive_listing(Language::En, 1, 1), "Listing…");
        assert_eq!(
            archive_listing(Language::Id, 2, 7),
            "Membaca isi… (percobaan 2 dari 7)"
        );
        assert_eq!(
            archive_summary(Language::En, 48, 2, 311_000_000),
            "48 images · 2 videos · 311.0 MB unpacked"
        );
        assert_eq!(
            archive_summary(Language::En, 1, 1, 5),
            "1 image · 1 video · 5 bytes unpacked"
        );
        assert_eq!(
            archive_summary(Language::Id, 3, 0, 2_000),
            "3 gambar · 0 video · 2.0 KB setelah diekstrak"
        );
        assert_eq!(in_archives(Language::En, "50"), "(+50 in archives)");
        assert_eq!(listing_all(Language::En, 12, 30), "Listing 12/30 archives");
        assert_eq!(listing_all(Language::Id, 0, 1), "Membaca isi 0/1 arsip");
        assert_eq!(listing_failed(Language::En, 0, 0), None);
        assert_eq!(
            listing_failed(Language::En, 3, 1).unwrap(),
            "3 archives need a password · 1 could not be listed"
        );
        assert_eq!(
            listing_failed(Language::En, 1, 0).unwrap(),
            "1 archive needs a password"
        );
        assert_eq!(
            listing_failed(Language::Id, 0, 2).unwrap(),
            "2 arsip tidak bisa dibaca"
        );
    }

    #[test]
    fn finished_sizes_says_how_much_smaller_or_larger() {
        let smaller = Sizes {
            files: 1240,
            input: 18_400_000_000,
            output: 6_100_000_000,
        };
        assert_eq!(
            finished_sizes(Language::En, smaller),
            "1240 files · 18.4 GB → 6.1 GB (67% smaller)."
        );
        assert_eq!(
            finished_sizes(Language::Id, smaller),
            "1240 file · 18.4 GB → 6.1 GB (67% lebih kecil)."
        );
        let larger = Sizes {
            files: 1,
            input: 1_000_000,
            output: 1_150_000,
        };
        assert_eq!(
            finished_sizes(Language::En, larger),
            "1 file · 1.0 MB → 1.1 MB (15% larger)."
        );
        let empty = Sizes {
            files: 2,
            input: 0,
            output: 0,
        };
        assert_eq!(
            finished_sizes(Language::En, empty),
            "2 files · 0 bytes → 0 bytes."
        );
    }
}
