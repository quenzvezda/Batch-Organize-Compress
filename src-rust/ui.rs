mod setup;

use batch_mover::{
    archive,
    engine::{Command, Engine, Event},
    groups::{self, Activity, Filter, Group, GroupKind, Navigation, Overview, Status},
    input,
    model::*,
    paths::display as display_path,
    power::PendingShutdown,
    runtime::{self, Locations},
    session,
    settings::{self, Remembered, Sections},
    tools, vault,
};
use eframe::egui::{self, Color32, RichText, Vec2};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant, SystemTime},
};

const BG: Color32 = Color32::from_rgb(14, 19, 28);
const PANEL: Color32 = Color32::from_rgb(19, 26, 38);
const CARD: Color32 = Color32::from_rgb(24, 33, 47);
const LINE: Color32 = Color32::from_rgb(43, 56, 75);
const TEXT: Color32 = Color32::from_rgb(229, 237, 248);
const MUTED: Color32 = Color32::from_rgb(142, 160, 184);
const BLUE: Color32 = Color32::from_rgb(105, 166, 255);
const GREEN: Color32 = Color32::from_rgb(105, 211, 169);
const AMBER: Color32 = Color32::from_rgb(244, 192, 104);
const RED: Color32 = Color32::from_rgb(248, 135, 143);
const VIOLET: Color32 = Color32::from_rgb(190, 160, 255);

/// Applies the theme and installs the CJK fallback fonts. The font report is for the log.
pub fn configure(ctx: &egui::Context) -> crate::fonts::Report {
    let mut style = (*ctx.style()).clone();
    style.visuals = egui::Visuals::dark();
    style.visuals.panel_fill = PANEL;
    style.visuals.window_fill = CARD;
    style.visuals.extreme_bg_color = BG;
    style.visuals.faint_bg_color = CARD;
    style.visuals.override_text_color = Some(TEXT);
    style.visuals.selection.bg_fill = Color32::from_rgb(43, 78, 124);
    style.visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0_f32, LINE);
    style.visuals.widgets.inactive.bg_fill = Color32::from_rgb(33, 46, 65);
    style.visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(33, 46, 65);
    style.visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, LINE);
    style.visuals.widgets.hovered.bg_fill = Color32::from_rgb(44, 63, 89);
    style.visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(44, 63, 89);
    style.visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0_f32, BLUE);
    style.visuals.widgets.active.bg_fill = Color32::from_rgb(53, 86, 132);
    style.visuals.widgets.active.weak_bg_fill = Color32::from_rgb(53, 86, 132);
    style.spacing.item_spacing = Vec2::new(10.0, 9.0);
    style.spacing.button_padding = Vec2::new(14.0, 9.0);
    style.spacing.interact_size = Vec2::new(40.0, 34.0);
    style
        .text_styles
        .insert(egui::TextStyle::Body, egui::FontId::proportional(15.0));
    style
        .text_styles
        .insert(egui::TextStyle::Button, egui::FontId::proportional(14.0));
    style
        .text_styles
        .insert(egui::TextStyle::Small, egui::FontId::proportional(12.0));
    style
        .text_styles
        .insert(egui::TextStyle::Heading, egui::FontId::proportional(25.0));
    ctx.set_style(style);
    crate::fonts::install(ctx)
}

/// The window and taskbar icon: the 256 px app icon frame (assets/logo/design-note.md).
/// eframe scales it to the system's big and small icon sizes itself; the executable's own
/// icon resource (build.rs) carries the pixel-fitted small frames for Explorer.
pub fn icon() -> egui::IconData {
    const PNG: &[u8] = include_bytes!("../assets/logo/icon/png/batch-mover-256.png");
    match decode_png(PNG) {
        Some(image) => egui::IconData {
            width: image.width(),
            height: image.height(),
            rgba: image.into_raw(),
        },
        // Unreachable with the bundled file (see the test); an empty icon means the OS default.
        None => egui::IconData::default(),
    }
}

/// Displayed size of the header mark in points; the 96 px texture stays sharp up to 3x scaling.
const HEADER_MARK_SIZE: f32 = 30.0;
const HEADER_MARK_PNG: &[u8] =
    include_bytes!("../assets/logo/mark/png/batch-mover-mark-dark-96.png");

/// The logo mark for the dark header panel (mist and amber cards, transparent gap).
fn header_mark(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let image = decode_png(HEADER_MARK_PNG)?;
    let size = [image.width() as usize, image.height() as usize];
    let image = egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw());
    // Mipmaps: the texture is drawn at about a third of its size on 100% displays.
    let options = egui::TextureOptions {
        mipmap_mode: Some(egui::TextureFilter::Linear),
        ..egui::TextureOptions::LINEAR
    };
    Some(ctx.load_texture("header_mark", image, options))
}

fn decode_png(bytes: &[u8]) -> Option<image::RgbaImage> {
    image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
        .ok()
        .map(|image| image.into_rgba8())
}

/// Windows `/t` above 0 implies `/f`, so this warning is shown wherever shutdown is offered.
const FORCE_CLOSE_WARNING: &str = "Windows force-closes other open apps when the delay ends, so unsaved work in them can be lost.";

/// A shutdown the engine scheduled or restored. Stays visible until cancelled or dismissed.
struct ShutdownBanner {
    pending: PendingShutdown,
    /// Read back from the shutdown record at startup; it may have been cancelled elsewhere.
    restored: bool,
    /// The last cancel attempt failed, so the shutdown may still happen.
    cancel_error: Option<String>,
}
impl ShutdownBanner {
    fn remaining(&self) -> Duration {
        self.pending
            .deadline
            .duration_since(SystemTime::now())
            .unwrap_or_default()
    }
}

/// How every vault entry is shown: the same mask whatever the password's length.
const MASK: &str = "••••••";

/// The vault file as the setup shows it: how many passwords it holds, or why it cannot be
/// read. Read again when the path, the file's size or its modified time changes; the
/// passwords themselves are dropped right after counting.
struct VaultView {
    path: String,
    stamp: Option<(Option<SystemTime>, u64)>,
    checked: bool,
    exists: bool,
    loaded: Result<usize, String>,
}
impl Default for VaultView {
    fn default() -> Self {
        Self {
            path: String::new(),
            stamp: None,
            checked: false,
            exists: false,
            loaded: Ok(0),
        }
    }
}
impl VaultView {
    fn refresh(&mut self, path: &str) {
        let path = path.trim();
        let stamp = std::fs::metadata(path)
            .ok()
            .map(|m| (m.modified().ok(), m.len()));
        if self.checked && self.path == path && self.stamp == stamp {
            return;
        }
        self.path = path.to_owned();
        self.stamp = stamp;
        self.checked = true;
        self.exists = Path::new(path).is_file();
        self.loaded = if path.is_empty() {
            Err("Choose the password vault file under Advanced · conversion tools.".to_owned())
        } else if !Path::new(path).is_absolute() {
            // It would be written into the working folder, which may be the app's own.
            Err("Enter the full path of the password vault, such as C:\\Users\\…\\archive_passwords.json.".to_owned())
        } else {
            vault::load(Path::new(path))
                .map(|passwords| passwords.len())
                .map_err(|error| format!("{error:#}"))
        };
    }
    /// Read the file again on the next frame, also when its time and size did not change.
    fn invalidate(&mut self) {
        self.checked = false;
    }
}

/// The text typed into the Add password dialog, dropped when the dialog closes.
#[derive(Default)]
struct AddPassword {
    text: String,
    /// Shows the typed text instead of dots.
    show: bool,
    focused: bool,
    error: Option<String>,
}

/// `1 password`, `3 passwords`.
fn passwords(count: usize) -> String {
    format!("{count} password{}", if count == 1 { "" } else { "s" })
}

pub struct App {
    engine: Engine,
    /// The logo mark in the header, uploaded on the first frame. `Some(None)`: it could not
    /// be decoded, so the header shows the name alone (not retried every frame).
    header_mark: Option<Option<egui::TextureHandle>>,
    checkpoint: PathBuf,
    /// The bundled presets folder beside the app, where Preset Browse starts.
    presets: PathBuf,
    /// The former default vault beside the app (`vault::legacy_path`). A restored queue
    /// that recorded it uses the copy in the data folder instead, once that exists.
    legacy_vault: PathBuf,
    batch: Option<Session>,
    input: String,
    output: String,
    archived_originals: String,
    inventory: Option<(String, input::Inventory)>,
    archive_prompt: bool,
    handbrake: String,
    sevenzip: String,
    /// The archive password vault file. Only its path and password count live in the UI.
    vault: String,
    vault_view: VaultView,
    /// The open Add password dialog.
    vault_add: Option<AddPassword>,
    /// The vault entry (0-based) whose removal waits for confirmation, and the count shown.
    vault_remove: Option<(usize, usize)>,
    /// The last vault change or error, shown in the Archive passwords section.
    vault_hint: Option<(String, bool)>,
    preset: String,
    /// Preset path and the `PresetName` read from it, cached so the file is parsed once per change.
    preset_name: (String, Option<String>),
    /// Off copies every source file unchanged.
    convert: bool,
    /// Extract the archives in the source root before planning.
    start_after_extract: bool,
    quality: u8,
    width: u32,
    height: u32,
    flatten: bool,
    rename: bool,
    keep_modified_time: bool,
    sound: SoundSettings,
    shutdown: ShutdownSettings,
    /// Parallel images and copies: Auto or a fixed number (Advanced).
    parallel: Parallel,
    pending_shutdown: Option<ShutdownBanner>,
    notice: Option<(String, bool)>,
    /// A command of ours is not answered yet (`Event::Handled` below `sent`): the buttons
    /// that send one are disabled, so a second click cannot queue the same command again.
    pending: bool,
    /// Commands sent through `send` and the count the engine reported handled.
    sent: u64,
    handled: u64,
    /// What the last click asked for, shown before the engine answers (`shown_state`).
    requested: Option<Requested>,
    closing: bool,
    filter: Filter,
    /// The queue grouped by first-level parent, rebuilt with every snapshot.
    overview: Overview,
    /// The active group and current file, held between two files (`groups::Activity`).
    activity: Activity,
    /// The open group, or the overview.
    nav: Navigation,
    selected: Option<uuid::Uuid>,
    /// Scroll the open group's list to this job on the next frame (Show current).
    scroll_to: Option<uuid::Uuid>,
    /// Latest progress per job in flight (videos, copies, archives), valid only while that
    /// job is still running.
    progress: HashMap<uuid::Uuid, VideoProgress>,
    /// The parallel limit the engine reported for this run, and whether Auto chose it.
    limit: Option<(usize, bool)>,
    /// The running jobs Force stop was clicked for, while its confirmation is open.
    force_stop: Option<Vec<uuid::Uuid>>,
    /// Discovered tools and the folders beside the app, for the remembered settings.
    defaults: settings::Defaults,
    /// `settings.json`: what is remembered and when it is written.
    remembered: Remembered,
    /// The open sidebar sections, as the headers show them now.
    sections: Sections,
    /// The remembered window placement, applied on the first frame.
    restore_window: Option<settings::Window>,
    /// Frames drawn; the window geometry is tracked from the third on, once the restored
    /// placement has been applied.
    frames: u64,
    /// The last save failed; shown once, not on every retry.
    settings_failed: bool,
    /// First-run tool setup, the scan's tool question and the HandBrakeCLI download.
    tools: setup::ToolsView,
    /// Where tool discovery looks (`runtime::Locations::search`).
    search: tools::Search,
    /// The application data folder; downloaded tools go to `tools\` in it.
    data: PathBuf,
}

/// Mouse-driven scroll areas: the wheel and the scroll bar, not dragging the content. egui's
/// drag-to-scroll (meant for touch screens) starts on every press that lands on a widget which
/// does not drag itself, such as a ComboBox, a section header or a list row. The press frame
/// then scrolls by the pointer movement batched into that frame, and the release flings the
/// area with the pointer's speed: clicking Parallel images after moving down to it threw the
/// setup column up towards the top.
const MOUSE_SCROLL: egui::scroll_area::ScrollSource = egui::scroll_area::ScrollSource {
    drag: false,
    ..egui::scroll_area::ScrollSource::ALL
};

impl App {
    /// The sidebar starts with the remembered settings (`settings.json`), else the defaults.
    pub fn new(
        locations: Locations,
        fonts: crate::fonts::Report,
        loaded: settings::Loaded,
    ) -> Self {
        let engine = Engine::spawn(locations.checkpoint.clone());
        // Not through send(): this is no user action, so no spinner and no cleared notice.
        let _ = engine.commands.send(Command::Log {
            level: fonts.level(),
            event: "fonts_loaded",
            data: fonts.data(),
        });
        let defaults = settings::Defaults::from_locations(&locations);
        let first_run = loaded.settings.tools_setup.is_none();
        let setup = &loaded.settings.setup;
        let paths = setup.resolve(&defaults);
        let migrated = locations.migrations.iter().map(runtime::Migration::notice);
        let notices: Vec<String> = [loaded.notice(), paths.notice()]
            .into_iter()
            .flatten()
            .chain(migrated)
            .collect();
        let failed = locations.migrations.iter().any(|m| m.error.is_some());
        let notice =
            (!notices.is_empty()).then(|| (notices.join(" "), loaded.problem.is_some() || failed));
        log_locations(&engine, &locations);
        log_settings_loaded(&engine, &loaded, &paths);
        let mut app = Self {
            engine,
            header_mark: None,
            presets: locations.presets.clone(),
            legacy_vault: vault::legacy_path(&locations.root),
            checkpoint: locations.checkpoint,
            batch: None,
            input: display_path(&paths.input),
            output: display_path(&paths.output),
            archived_originals: setup.archived_originals.as_deref().map_or_else(
                || display_path(&input::default_archived_originals(&paths.input)),
                display_path,
            ),
            inventory: None,
            archive_prompt: false,
            handbrake: display_path(&paths.handbrake),
            sevenzip: display_path(&paths.sevenzip),
            vault: display_path(&paths.vault),
            vault_view: VaultView::default(),
            vault_add: None,
            vault_remove: None,
            vault_hint: None,
            preset: display_path(&paths.preset),
            preset_name: (String::new(), None),
            convert: setup.convert,
            start_after_extract: setup.start_after_extract,
            quality: setup.quality,
            width: setup.resolution[0],
            height: setup.resolution[1],
            flatten: setup.reorganize,
            rename: setup.rename,
            keep_modified_time: setup.keep_modified_time,
            sound: setup.sound.into(),
            // Never remembered on: only the delay is. A later batch must not shut the PC
            // down because an earlier one was set to.
            shutdown: ShutdownSettings {
                enabled: false,
                delay_minutes: setup.shutdown_delay_minutes,
            },
            parallel: setup.parallel,
            pending_shutdown: None,
            notice,
            pending: false,
            sent: 0,
            handled: 0,
            requested: None,
            closing: false,
            filter: Filter::All,
            overview: Overview::default(),
            activity: Activity::default(),
            nav: Navigation::default(),
            selected: None,
            scroll_to: None,
            progress: HashMap::new(),
            limit: None,
            force_stop: None,
            remembered: Remembered::new(&loaded, settings::Setup::default()),
            sections: loaded.settings.sections,
            restore_window: loaded.settings.window,
            defaults,
            frames: 0,
            settings_failed: false,
            tools: setup::ToolsView::default(),
            search: locations.search.clone(),
            data: locations.data.clone(),
        };
        // What the sidebar starts with is not a change. A stored override that no longer
        // exists shows the default but stays stored (the drive may come back) until the user
        // changes that field or scans with the default.
        let seen = app.setup();
        app.remembered.resync(seen);
        // Until setup was closed once (also for settings written before it existed).
        if first_run {
            app.open_tools("first_run");
        }
        app
    }
    /// The sidebar as `settings.json` stores it: folders as typed, paths that differ from
    /// discovery as overrides. Never the shutdown checkbox.
    fn setup(&self) -> settings::Setup {
        let d = &self.defaults;
        settings::Setup {
            input: settings::folder(&self.input),
            output: settings::folder(&self.output),
            archived_originals: settings::override_of(
                &self.archived_originals,
                &input::default_archived_originals(Path::new(self.input.trim())),
            ),
            convert: self.convert,
            auto_extract: self.remembered.settings().setup.auto_extract,
            start_after_extract: self.start_after_extract,
            quality: self.quality,
            resolution: [self.width, self.height],
            preset: settings::override_of(&self.preset, &d.preset),
            reorganize: self.flatten,
            rename: self.rename,
            keep_modified_time: self.keep_modified_time,
            sound: self.sound.into(),
            shutdown_delay_minutes: self.shutdown.delay_minutes,
            parallel: self.parallel,
            vault: settings::override_of(&self.vault, &d.vault),
            tools: settings::Tools {
                handbrake: settings::override_of(&self.handbrake, &d.handbrake),
                sevenzip: settings::override_of(&self.sevenzip, &d.sevenzip),
            },
        }
    }
    /// After the frame's widgets: take over what the user changed, follow the window, and
    /// write `settings.json` when a change is due.
    fn track_settings(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        self.frames += 1;
        if self.frames == 1 {
            self.restore_window(ctx);
        } else if self.frames >= 3
            && let Some(window) = current_window(ctx, self.remembered.settings().window)
        {
            self.remembered.set_window(window, now);
        }
        let setup = self.setup();
        self.remembered.observe(setup, now);
        self.remembered.set_sections(self.sections, now);
        if let Some(saved) = self.remembered.poll(now) {
            self.report_save(saved);
        }
    }
    /// Put the window where it was, unless that is no longer on a monitor. The size was
    /// already given when the window was created (`main`).
    fn restore_window(&mut self, ctx: &egui::Context) {
        let Some(window) = self.restore_window.take() else {
            return;
        };
        let scale = ctx.pixels_per_point();
        let position = settings::restorable_position(&window, scale);
        if let Some([x, y]) = position {
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(
                x as f32 / scale,
                y as f32 / scale,
            )));
        }
        if window.maximized {
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
        }
        let _ = self.engine.commands.send(Command::Log {
            level: if position.is_some() { "INFO" } else { "WARN" },
            event: "settings_window_restored",
            data: serde_json::json!({
                "x": window.x, "y": window.y, "width": window.width, "height": window.height,
                "maximized": window.maximized, "position_used": position.is_some(),
                "monitors": settings::work_areas(),
            }),
        });
    }
    /// Log a save; show a failure once until a save succeeds again.
    fn report_save(&mut self, saved: settings::Saved) {
        let path = self.remembered.path().display().to_string();
        let (level, event, data) = match &saved.result {
            Ok(bytes) => {
                self.settings_failed = false;
                (
                    "INFO",
                    "settings_saved",
                    serde_json::json!({"path":path,"reason":saved.reason,"bytes":bytes}),
                )
            }
            Err(error) => {
                if !self.settings_failed {
                    self.notice = Some((format!("{error:#}"), true));
                }
                self.settings_failed = true;
                (
                    "ERROR",
                    "settings_save_failed",
                    serde_json::json!({"path":path,"reason":saved.reason,"error":format!("{error:#}")}),
                )
            }
        };
        let _ = self
            .engine
            .commands
            .send(Command::Log { level, event, data });
    }
    fn send(&mut self, command: Command) {
        let requested = match command {
            Command::Pause => Some(Requested::Pause),
            _ => None,
        };
        match self.engine.commands.send(command) {
            Ok(()) => {
                self.sent += 1;
                self.pending = true;
                // Another command (a setting) sent before the Pause is answered keeps it.
                if requested.is_some() {
                    self.requested = requested;
                }
                self.notice = None;
            }
            Err(error) => self.notice = Some((error.to_string(), true)),
        }
    }
    /// The batch state the action bar shows: the engine's, except that a Pause click shows
    /// Pausing at once, before the engine has answered.
    fn shown_state(&self) -> Option<BatchState> {
        let state = self.batch.as_ref().map(|s| s.state);
        match (self.pending, self.requested, state) {
            (true, Some(Requested::Pause), Some(BatchState::Running | BatchState::Finalizing)) => {
                Some(BatchState::Pausing)
            }
            _ => state,
        }
    }
    fn config(&self) -> Config {
        Config {
            input: self.input.clone().into(),
            output: self.output.clone().into(),
            handbrake: self.handbrake.clone().into(),
            sevenzip: self.sevenzip.clone().into(),
            vault: self.vault.trim().into(),
            preset: self.preset.clone().into(),
            convert: self.convert,
            quality: self.quality,
            resolution: [self.width, self.height],
            auto_extract: false,
            reorganize: self.flatten,
            rename: self.rename,
            keep_modified_time: self.keep_modified_time,
            sound: self.sound,
            shutdown: self.shutdown,
            parallel: self.parallel,
        }
    }
    fn can_edit(&self) -> bool {
        !self.pending
            && self
                .batch
                .as_ref()
                .is_none_or(|s| matches!(s.state, BatchState::Finished | BatchState::Stopped))
    }
    /// Scan only needs Input. Output is checked when a batch starts.
    fn folders_ready(&self) -> bool {
        Path::new(self.input.trim()).is_dir()
    }
    fn inventory(&self) -> Option<&input::Inventory> {
        self.inventory
            .as_ref()
            .and_then(|(source, inventory)| (source == self.input.trim()).then_some(inventory))
    }
    fn scan_input(&mut self) {
        self.inventory = None;
        self.send(Command::ScanInput(self.config().input));
    }
    fn extract_archives(&mut self) {
        self.remembered.commit(self.setup(), Instant::now());
        self.send(Command::ExtractArchives {
            config: self.config(),
            setup: ArchiveSetup {
                archived_originals: self.archived_originals.trim().into(),
                start_after_extract: self.start_after_extract,
            },
        });
    }
    fn start_batch(&mut self) {
        self.remembered.commit(self.setup(), Instant::now());
        self.send(Command::StartBatch(self.config()));
    }
    /// Progress of `job`, only while it is running.
    fn live_progress(&self, job: &Job) -> Option<VideoProgress> {
        (job.state == JobState::Running)
            .then(|| self.progress.get(&job.id).copied())
            .flatten()
    }
    /// The jobs the engine runs now, in queue order: several images or copies, or one video
    /// or archive.
    fn running_jobs(&self) -> Vec<&Job> {
        match &self.batch {
            Some(s) => self
                .overview
                .running
                .iter()
                .map(|&(i, _)| &s.jobs[i])
                .collect(),
            None => Vec::new(),
        }
    }
    /// The job the engine runs now when it runs exactly one.
    fn running_job(&self) -> Option<&Job> {
        match self.running_jobs()[..] {
            [job] => Some(job),
            _ => None,
        }
    }
    /// The combined progress of the files in flight that report one (videos, copies), as a
    /// fraction of them all; `None` when none does (images).
    fn combined_progress(&self) -> Option<f32> {
        let running = self.running_jobs();
        let known: Vec<f32> = running
            .iter()
            .filter_map(|job| self.file_progress(job))
            .collect();
        (!known.is_empty()).then(|| known.iter().sum::<f32>() / running.len() as f32)
    }
    /// The file "Now converting" names: the running one, or between two files the one that
    /// ran last (`groups::Activity`).
    fn current_job(&self) -> Option<(&Job, &groups::Current)> {
        let current = self.activity.current()?;
        let job = self.batch.as_ref()?.jobs.get(current.index)?;
        Some((job, current))
    }
    /// Work is in progress, so the spinners turn: a file runs or the next one is starting.
    /// Never while paused, finished or finalizing.
    fn spinning(&self) -> bool {
        self.activity.current().is_some()
            && self
                .batch
                .as_ref()
                .is_some_and(|s| matches!(s.state, BatchState::Running | BatchState::Pausing))
    }
    /// Encoded fraction of a running video. `None` for images and during the date restore,
    /// whose last encode progress would read as a stuck 100%.
    fn file_progress(&self, job: &Job) -> Option<f32> {
        (job.step == Step::Convert)
            .then(|| self.live_progress(job))
            .flatten()
            .map(|p| p.fraction())
    }
    fn receive(&mut self, ctx: &egui::Context) {
        loop {
            let event = match self.engine.events.try_recv() {
                Ok(event) => event,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    // The engine thread is gone: nothing will answer, so do not keep the
                    // buttons waiting.
                    if self.pending && !self.closing {
                        self.pending = false;
                        self.notice =
                            Some(("The conversion engine stopped unexpectedly.".into(), true));
                    }
                    break;
                }
            };
            // Only `Handled` answers a command. Snapshots of steady progress used to clear
            // `pending` too, so a Pause still waiting in the engine's queue showed an enabled
            // Pause button again, and a second click queued a second Pause.
            if let Event::Handled(count) = event {
                self.handled = count;
                self.pending = self.handled < self.sent;
                if !self.pending {
                    self.requested = None;
                }
                continue;
            }
            if let Event::Progress { job, progress } = event {
                self.progress.insert(job, progress);
                continue;
            }
            if let Event::Parallel { limit, auto } = event {
                self.limit = Some((limit, auto));
                continue;
            }
            // Sent when a batch finishes or at startup, not as a command response, so it
            // keeps `pending` too.
            if let Event::ShutdownScheduled { pending, restored } = event {
                self.pending_shutdown = Some(ShutdownBanner {
                    pending,
                    restored,
                    cancel_error: None,
                });
                continue;
            }
            match event {
                Event::Progress { .. }
                | Event::Parallel { .. }
                | Event::ShutdownScheduled { .. }
                | Event::Handled(_) => {
                    unreachable!("handled above")
                }
                Event::ShutdownCancelled => {
                    self.pending_shutdown = None;
                    self.notice = Some(("Shutdown cancelled.".into(), false));
                }
                Event::ShutdownNotPending => {
                    self.pending_shutdown = None;
                    self.notice = Some((
                        "No shutdown was pending. It may have been cancelled outside Batch Mover."
                            .into(),
                        false,
                    ));
                }
                Event::ShutdownCancelFailed(error) => {
                    if let Some(pending) = &mut self.pending_shutdown {
                        pending.cancel_error = Some(error.clone());
                    }
                    self.notice = Some((format!("Shutdown was not cancelled: {error}"), true));
                }
                Event::ConfirmationRequired {
                    request_id,
                    title,
                    message,
                } => {
                    let answer = rfd::MessageDialog::new()
                        .set_title(title)
                        .set_description(message)
                        .set_level(rfd::MessageLevel::Warning)
                        .set_buttons(rfd::MessageButtons::YesNo)
                        .show();
                    self.send(Command::ConfirmPlan {
                        request_id,
                        accepted: answer == rfd::MessageDialogResult::Yes,
                    });
                }
                Event::ToolsRequired { request_id, needs } => {
                    self.tools.hint = None;
                    self.tools.prompt = Some(setup::Prompt { request_id, needs });
                }
                Event::PlanCancelled => {
                    self.notice = Some(("Scan cancelled. No conversion was started.".into(), false))
                }
                Event::Notice(message) => self.notice = Some((message, false)),
                Event::InputScanned { inventory, prompt } => {
                    self.archive_prompt = prompt && inventory.archive_sets > 0;
                    self.inventory = Some((self.input.trim().to_owned(), inventory));
                }
                Event::Snapshot(batch) => {
                    if self.batch.as_ref().is_none_or(|s| s.id != batch.id) {
                        self.inventory = None;
                        self.input = display_path(&batch.config.input);
                        self.output = display_path(&batch.config.output);
                        self.preset = display_path(&batch.config.preset);
                        self.handbrake = display_path(&batch.config.handbrake);
                        self.sevenzip = display_path(&batch.config.sevenzip);
                        self.vault = display_path(&batch.config.vault);
                        if let Some(setup) = &batch.archive_setup {
                            self.archived_originals = display_path(&setup.archived_originals);
                            self.start_after_extract = setup.start_after_extract;
                        }
                        self.vault_hint = None;
                        self.convert = batch.config.convert;
                        self.quality = batch.config.quality;
                        [self.width, self.height] = batch.config.resolution;
                        self.flatten = batch.config.reorganize;
                        self.rename = batch.config.rename;
                        self.keep_modified_time = batch.config.keep_modified_time;
                        self.sound = batch.config.sound;
                        self.shutdown = batch.config.shutdown;
                        self.parallel = batch.config.parallel;
                        // The queue's own settings: shown, not remembered (`settings`).
                        self.remembered.resync(self.setup());
                        self.selected = None;
                        self.filter = Filter::All;
                        self.nav = Navigation::default();
                        self.scroll_to = None;
                    }
                    // Grouped once per snapshot; progress events only move the active row.
                    self.overview = Overview::new(&batch);
                    // Progress of jobs that ended is stale.
                    let running: std::collections::HashSet<_> = self
                        .overview
                        .running
                        .iter()
                        .map(|&(i, _)| batch.jobs[i].id)
                        .collect();
                    self.progress.retain(|id, _| running.contains(id));
                    self.activity.sync(&batch, &self.overview);
                    self.nav.sync(&self.overview);
                    self.batch = Some(*batch);
                }
                Event::Error(error) => self.notice = Some((error, true)),
                Event::Closed => {
                    self.closing = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }
    fn restore(&mut self) {
        match session::load(&self.checkpoint) {
            Ok(mut batch) => {
                if let Some(vault) = restored_vault(
                    &batch.config.vault,
                    &self.legacy_vault,
                    &self.defaults.vault,
                ) {
                    let _ = self.engine.commands.send(Command::Log {
                        level: "INFO",
                        event: "restored_vault_mapped",
                        data: serde_json::json!({"from": batch.config.vault, "to": vault}),
                    });
                    batch.config.vault = vault;
                }
                self.send(Command::Start(batch))
            }
            Err(error) => self.notice = Some((format!("{error:#}"), true)),
        }
    }
    fn header(&mut self, ctx: &egui::Context) {
        if self.header_mark.is_none() {
            self.header_mark = Some(header_mark(ctx));
        }
        let mark = self.header_mark.clone().flatten();
        egui::TopBottomPanel::top("header")
            .frame(
                egui::Frame::new()
                    .fill(PANEL)
                    .inner_margin(egui::Margin::symmetric(24, 10)),
            )
            .show(ctx, |ui| {
                // The window title already names the app, so the header stays one slim row.
                // Batch status lives in the action bar only.
                ui.horizontal(|ui| {
                    if let Some(mark) = &mark {
                        ui.add(egui::Image::from_texture(egui::load::SizedTexture::new(
                            mark.id(),
                            Vec2::splat(HEADER_MARK_SIZE),
                        )));
                    }
                    ui.label(RichText::new("Batch Mover").size(20.0).strong());
                    ui.label(
                        RichText::new("A clearer path from source to finished media.")
                            .color(MUTED)
                            .size(13.0),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Open logs").clicked() {
                            let path = self
                                .checkpoint
                                .parent()
                                .unwrap_or(Path::new("."))
                                .join("logs");
                            let result =
                                std::fs::create_dir_all(&path).and_then(|_| open_folder(&path));
                            if let Err(error) = result {
                                self.notice = Some((format!("Cannot open logs: {error}"), true));
                            }
                        }
                    });
                });
            });
    }
    fn shutdown_banner(&mut self, ctx: &egui::Context) {
        let Some(pending) = &self.pending_shutdown else {
            return;
        };
        let remaining = pending.remaining();
        let failed = self.batch.as_ref().map_or(0, Session::failed);
        let at = clock_time(pending.pending.deadline);
        let (title, hint) = if let Some(error) = &pending.cancel_error {
            (
                "Shutdown may still happen".to_owned(),
                format!("Cancelling failed: {error}. Try again, or run shutdown /a."),
            )
        } else if remaining.is_zero() {
            (
                "Shutdown time reached".to_owned(),
                "If Windows is still running, the shutdown was cancelled or blocked elsewhere."
                    .to_owned(),
            )
        } else {
            let seconds = remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0);
            let left = duration_text(seconds);
            if pending.restored {
                // Windows cannot be asked whether it is still pending, so do not claim it.
                (
                    format!("Shutdown scheduled by Batch Mover for {at}, in {left}"),
                    format!(
                        "Shown again after a restart; it may have been cancelled outside Batch Mover. {FORCE_CLOSE_WARNING}"
                    ),
                )
            } else {
                let mut hint = FORCE_CLOSE_WARNING.to_owned();
                if failed > 0 {
                    hint = format!("{failed} file(s) failed. {hint}");
                }
                (format!("Windows shuts down at {at}, in {left}"), hint)
            }
        };
        let can_dismiss = pending.cancel_error.is_some() || remaining.is_zero();
        let mut dismiss = false;
        egui::TopBottomPanel::top("shutdown_banner")
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgb(66, 50, 24))
                    .inner_margin(egui::Margin::symmetric(24, 10)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new(title).strong().color(AMBER));
                        ui.label(RichText::new(hint).size(12.0).color(TEXT));
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // Not gated on `pending`: cancelling must stay possible at all times.
                        if ui
                            .button(RichText::new("Cancel shutdown").strong())
                            .on_hover_text("Run shutdown /a to abort the scheduled shutdown.")
                            .clicked()
                        {
                            self.send(Command::CancelShutdown);
                        }
                        if can_dismiss && ui.button("Dismiss").clicked() {
                            dismiss = true;
                        }
                    });
                });
            });
        if dismiss {
            self.pending_shutdown = None;
        }
    }
    fn settings(&mut self, ctx: &egui::Context) {
        let enabled = self.can_edit();
        egui::SidePanel::left("setup")
            .resizable(true)
            .default_width(420.0)
            .width_range(360.0..=600.0)
            .frame(egui::Frame::new().fill(PANEL).inner_margin(18))
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                // A solid bar that reserves its own space makes it obvious the
                // setup column scrolls; floating bars stay hidden until hovered.
                ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
                if !enabled {
                    // Pinned below the scroll area, which gets only the height left over. At
                    // the end of the scrolled content it appeared below the visible part when
                    // the setup was scrolled down before the queue locked it.
                    egui::TopBottomPanel::bottom("setup_locked_note")
                        .frame(egui::Frame::new().inner_margin(egui::Margin {
                            top: 10,
                            ..Default::default()
                        }))
                        .show_separator_line(false)
                        .show_inside(ui, |ui| {
                            ui.label(
                                RichText::new(
                                    "Pause and choose Edit setup to change these settings. Parallel images and Shutdown can be changed at any time.",
                                )
                                .size(12.0)
                                .color(MUTED),
                            );
                        });
                }
                egui::ScrollArea::vertical()
                    .id_salt("setup_scroll")
                    .scroll_source(MOUSE_SCROLL)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        eyebrow(ui, "BATCH SETUP");
                        ui.add_space(4.0);
                        ui.add_enabled_ui(enabled, |ui| {
                            full_card(ui, |ui| {
                                section(ui, "Folders", "Choose where your media goes.");
                                let default_archive =
                                    input::default_archived_originals(Path::new(self.input.trim()));
                                let follows_input = settings::override_of(
                                    &self.archived_originals, &default_archive,
                                ).is_none();
                                let source_error = path_field(
                                    ui, "Source folder", &mut self.input, PathPicker::Folder,
                                );
                                if follows_input {
                                    self.archived_originals = display_path(
                                        &input::default_archived_originals(Path::new(self.input.trim())),
                                    );
                                }
                                let errors = [
                                    source_error,
                                    path_field(
                                        ui,
                                        "Destination folder",
                                        &mut self.output,
                                        PathPicker::Folder,
                                    ),
                                    path_field(
                                        ui, "Archived originals", &mut self.archived_originals, PathPicker::Folder,
                                    ),
                                ];
                                if let Some(error) = errors.into_iter().flatten().next() {
                                    self.notice = Some((error, true));
                                }
                                ui.label(
                                    RichText::new("After extraction, original archives move to Archived originals.")
                                        .size(12.0)
                                        .color(GREEN),
                                );
                            });
                        });
                        ui.add_space(4.0);
                        full_card(ui, |ui| {
                            ui.add_enabled_ui(enabled, |ui| {
                                section(ui, "Archives", "Extract archives before starting a batch.");
                                check(ui, &mut self.start_after_extract, "Start batch after extraction")
                                    .on_hover_text(START_AFTER_EXTRACT_TIP);
                                check_hint(
                                    ui,
                                    "Extracted folders are added to Input.",
                                );
                            });
                            // Editable while a queue exists: add a password, then Retry failed.
                            self.vault_section(ui);
                        });
                        ui.add_space(4.0);
                        ui.add_enabled_ui(enabled, |ui| {
                            full_card(ui, |ui| {
                                section(ui, "Conversion", "Image and video output settings.");
                                check(ui, &mut self.convert, "Convert")
                                    .on_hover_text("Convert images to JPEG and videos to MP4; other files are skipped. Off copies every source file unchanged, including non-media files, without HandBrake.");
                                check_hint(
                                    ui,
                                    if self.convert {
                                        "Images become JPEG, videos MP4."
                                    } else {
                                        "Files are copied unchanged"
                                    },
                                );
                                ui.add_enabled_ui(self.convert, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.label("JPEG quality");
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.label(
                                                    RichText::new(format!("{}%", self.quality))
                                                        .color(BLUE)
                                                        .strong(),
                                                );
                                            },
                                        );
                                    });
                                    ui.spacing_mut().slider_width = ui.available_width();
                                    ui.add(
                                        egui::Slider::new(&mut self.quality, 1..=100)
                                            .show_value(false)
                                            .trailing_fill(true),
                                    );
                                    ui.label(
                                        RichText::new("Maximum image dimensions")
                                            .size(13.0)
                                            .color(MUTED),
                                    );
                                    ui.horizontal(|ui| {
                                        ui.add(
                                            egui::DragValue::new(&mut self.width)
                                                .range(1..=20000)
                                                .suffix(" px")
                                                .speed(10.0),
                                        );
                                        ui.label(RichText::new("×").color(MUTED));
                                        ui.add(
                                            egui::DragValue::new(&mut self.height)
                                                .range(1..=20000)
                                                .suffix(" px")
                                                .speed(10.0),
                                        );
                                    });
                                    if self.preset_name.0 != self.preset {
                                        self.preset_name =
                                            (self.preset.clone(), preset_name(Path::new(&self.preset)));
                                    }
                                    path_field_named(
                                        ui,
                                        "Video preset",
                                        &mut self.preset,
                                        PathPicker::Preset(self.presets.clone()),
                                        self.preset_name.1.clone(),
                                    );
                                });
                                ui.label(
                                    RichText::new(if self.convert {
                                        "Images: JPG    |    Videos: MP4"
                                    } else {
                                        "Every file is copied, also non-media files, with its name and modified time."
                                    })
                                    .size(12.0)
                                    .color(MUTED),
                                );
                            });
                            ui.add_space(4.0);
                            full_card(ui, |ui| {
                                section(
                                    ui,
                                    "Output organization",
                                    "Keep folders or simplify the result.",
                                );
                                check(ui, &mut self.flatten, "Re-organize child folders")
                                    .on_hover_text(
                                        "Keep each parent album and flatten child folders inside that album.",
                                    );
                                check_hint(
                                    ui,
                                    if self.flatten {
                                        "Child folders are flattened into each parent album."
                                    } else {
                                        "The folder structure is copied as-is."
                                    },
                                );
                                check(ui, &mut self.rename, "Rename within each parent")
                                    .on_hover_text("Use the album name and a counter starting at 1 for each parent. Root files keep their names.");
                                check_hint(
                                    ui,
                                    if self.rename {
                                        "Example: Album A 1.jpg"
                                    } else {
                                        "Original filenames are kept."
                                    },
                                );
                                // Copies always keep it, so the setting only applies to conversions.
                                let mut always = true;
                                let keep = if self.convert {
                                    &mut self.keep_modified_time
                                } else {
                                    &mut always
                                };
                                ui.add_enabled_ui(self.convert, |ui| {
                                    check(ui, keep, "Keep original modified time")
                                        .on_hover_text("Give each published file the modified time of its source file. Videos keep their recording date either way.")
                                        .on_disabled_hover_text("Copied files always keep their source's modified time.");
                                });
                                check_hint(
                                    ui,
                                    if !self.convert {
                                        "Copies always keep their source's modified time."
                                    } else if self.keep_modified_time {
                                        "Files show their source's modified time."
                                    } else {
                                        "Files show when they were converted."
                                    },
                                );
                            });
                            ui.add_space(6.0);
                            // Rarely changed, so it stays collapsed with its state in the title.
                            let sound = if self.sound.enabled {
                                format!("On · {}×", self.sound.repeats)
                            } else {
                                "Off".to_owned()
                            };
                            let header = egui::CollapsingHeader::new(format!("Completion sound · {sound}"))
                                .id_salt("completion_sound")
                                .default_open(self.sections.completion_sound)
                                .show(ui, |ui| {
                                    check(ui, &mut self.sound.enabled, "Play sound when batch finishes");
                                    ui.horizontal(|ui| {
                                        ui.label("Repeat");
                                        ui.add(egui::DragValue::new(&mut self.sound.repeats).range(1..=10).suffix(" times"));
                                        if ui.button("Test sound").clicked() {
                                            self.send(Command::TestSound(self.sound));
                                        }
                                    });
                                });
                            follow_open(ui, &header, &mut self.sections.completion_sound);
                        });
                        self.shutdown_section(ui);
                        self.parallel_section(ui);
                        {
                            let header = egui::CollapsingHeader::new("Advanced · conversion tools")
                                .id_salt("advanced_tools")
                                .default_open(self.sections.advanced)
                                .show(
                                ui,
                                |ui| {
                                    // Also while a queue exists: a tool set up now is used by
                                    // Retry failed.
                                    if ui
                                        .button("🛠 Set up tools…")
                                        .on_hover_text("Check HandBrakeCLI and 7-Zip, download HandBrakeCLI or locate them.")
                                        .clicked()
                                    {
                                        self.open_tools("advanced");
                                    }
                                    ui.add_enabled_ui(enabled, |ui| {
                                    path_field(
                                        ui,
                                        "HandBrakeCLI executable",
                                        &mut self.handbrake,
                                        PathPicker::Executable,
                                    );
                                    // Checked at scan time only when the source has archives.
                                    path_field(
                                        ui,
                                        "7-Zip executable (7z.exe)",
                                        &mut self.sevenzip,
                                        PathPicker::Executable,
                                    );
                                    path_field(
                                        ui,
                                        "Archive password vault (JSON)",
                                        &mut self.vault,
                                        PathPicker::Vault,
                                    );
                                    self.vault_view.refresh(&self.vault);
                                    let (text, color) = match &self.vault_view.loaded {
                                        Err(error) => (error.clone(), RED),
                                        Ok(_) if !self.vault_view.exists => (VAULT_NEW_HINT.to_owned(), MUTED),
                                        Ok(count) => (format!("{} · {VAULT_SHARE_HINT}", passwords(*count)), MUTED),
                                    };
                                    ui.label(RichText::new(text).size(12.0).color(color));
                                    });
                                },
                            );
                            follow_open(ui, &header, &mut self.sections.advanced);
                        }
                        // Keep the last card clear of the panel edge when scrolled to the end.
                        ui.add_space(16.0);
                    });
            });
    }
    /// Like the shutdown setting, editable while a queue exists, also while it runs: running
    /// files go on, and the engine starts the next ones up to the new limit.
    fn parallel_section(&mut self, ui: &mut egui::Ui) {
        let running = self
            .batch
            .as_ref()
            .is_some_and(|s| matches!(s.state, BatchState::Running | BatchState::Pausing));
        let now = self.limit.filter(|_| running).map(|(limit, _)| limit);
        let header = egui::CollapsingHeader::new(parallel_title(self.parallel, now))
            .id_salt("parallel_images_section")
            .default_open(self.sections.parallel_images)
            .show(ui, |ui| {
                let changed = parallel_setting(ui, &mut self.parallel);
                if self.batch.is_some() && !self.can_edit() {
                    ui.label(
                        RichText::new(if running {
                            "Changes apply to the next file that starts; files in progress go on."
                        } else {
                            "Changes apply to this queue when it runs."
                        })
                        .size(12.0)
                        .color(MUTED),
                    );
                }
                // Without a queue the setting travels with the next scan instead.
                if changed && self.batch.is_some() {
                    self.send(Command::SetParallel(self.parallel));
                }
            });
        follow_open(ui, &header, &mut self.sections.parallel_images);
    }
    /// Unlike the rest of the setup, editable while a queue exists: the engine stores the
    /// change for the upcoming finish. Locked once a shutdown is pending.
    fn shutdown_section(&mut self, ui: &mut egui::Ui) {
        let scheduled = self.pending_shutdown.is_some();
        let editable = !scheduled && (self.can_edit() || self.batch.is_some());
        let queued = !self.can_edit() && self.batch.is_some();
        let state = match (scheduled, self.shutdown.enabled) {
            (true, _) => "Scheduled".to_owned(),
            (false, true) => format!("On · {} min", self.shutdown.delay_minutes),
            (false, false) => "Off".to_owned(),
        };
        let header = egui::CollapsingHeader::new(format!("Shut down when finished · {state}"))
            .id_salt("shutdown_when_finished")
            .default_open(self.sections.shutdown)
            .show(ui, |ui| {
                let mut changed = false;
                ui.add_enabled_ui(editable, |ui| {
                    changed |= check(ui, &mut self.shutdown.enabled, "Shut down Windows when batch finishes")
                        .on_hover_text(format!("Runs once when the batch finishes, also if some files failed. Never after Stop, an error, or closing the app. {FORCE_CLOSE_WARNING}"))
                        .changed();
                    ui.horizontal(|ui| {
                        ui.label("Delay");
                        let delay = ui
                            .add(
                                egui::DragValue::new(&mut self.shutdown.delay_minutes)
                                    .range(
                                        ShutdownSettings::MIN_DELAY_MINUTES
                                            ..=ShutdownSettings::MAX_DELAY_MINUTES,
                                    )
                                    .speed(0.2)
                                    .suffix(" min"),
                            )
                            .on_hover_text("1 to 1440 whole minutes before Windows shuts down. You can cancel during this time.");
                        // Send once per edit, not on every frame of a drag.
                        changed |= delay.drag_stopped() || (delay.changed() && !delay.dragged());
                    });
                });
                let note = if scheduled {
                    "A shutdown is already scheduled. Changes here do not reschedule it; use Cancel shutdown in the banner to stop it."
                } else {
                    FORCE_CLOSE_WARNING
                };
                ui.label(RichText::new(note).size(12.0).color(AMBER));
                if queued && !scheduled {
                    ui.label(
                        RichText::new("Changes apply when the current batch finishes.")
                            .size(12.0)
                            .color(MUTED),
                    );
                }
                // Without a batch the setting travels with the next scan instead.
                if changed && self.batch.is_some() {
                    self.send(Command::SetShutdown(self.shutdown));
                }
            });
        follow_open(ui, &header, &mut self.sections.shutdown);
    }
    /// The password vault under Archives. Unlike the rest of the setup it is
    /// editable while a queue exists, because adding a password and then Retry failed is how
    /// an encrypted archive gets extracted. The passwords never reach the UI: it shows a mask
    /// and a position per entry, read from the file each time it changes.
    fn vault_section(&mut self, ui: &mut egui::Ui) {
        self.vault_view.refresh(&self.vault);
        let title = match &self.vault_view.loaded {
            Ok(count) => format!("🔑 Archive passwords · {count}"),
            Err(_) => "🔑 Archive passwords · cannot be read".to_owned(),
        };
        let header = egui::CollapsingHeader::new(title)
            .id_salt("archive_passwords")
            .default_open(self.sections.archive_passwords)
            .show(ui, |ui| {
                let shown = match &self.vault_view.loaded {
                    Ok(count) => *count,
                    Err(error) => {
                        ui.label(RichText::new(error).size(12.0).color(RED));
                        0
                    }
                };
                if shown == 0 && self.vault_view.loaded.is_ok() {
                    ui.label(
                        RichText::new("No passwords yet. Encrypted archives fail as Password required.")
                            .size(12.0)
                            .color(MUTED),
                    );
                }
                for index in 0..shown {
                    ui.allocate_ui_with_layout(
                        Vec2::new(ui.available_width(), 26.0),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            ui.label(RichText::new(MASK).strong().color(TEXT));
                            ui.label(RichText::new(format!("#{}", index + 1)).size(12.0).color(MUTED));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let remove = egui::Button::new(RichText::new("🗑").color(RED))
                                    .min_size(Vec2::new(30.0, 24.0));
                                if tip(ui.add(remove), &format!("Remove password #{} from the vault", index + 1))
                                    .clicked()
                                {
                                    self.vault_remove = Some((index, shown));
                                }
                            });
                        },
                    );
                }
                ui.horizontal(|ui| {
                    let add = ui.add_enabled(
                        self.vault_view.loaded.is_ok() && !self.vault.trim().is_empty(),
                        egui::Button::new("➕ Add password"),
                    );
                    if tip(add, ADD_PASSWORD_TIP).clicked() {
                        self.vault_add = Some(AddPassword::default());
                        self.vault_hint = None;
                    }
                });
                if let Some((hint, error)) = &self.vault_hint {
                    ui.label(RichText::new(hint).size(12.0).color(if *error { RED } else { GREEN }));
                }
                ui.label(
                    RichText::new(format!(
                        "Tried in this order after no password. Saved in plain text in {}; the file is set under Advanced.",
                        filename(Path::new(self.vault.trim()))
                    ))
                    .size(12.0)
                    .color(MUTED),
                );
            });
        follow_open(ui, &header, &mut self.sections.archive_passwords);
    }
    /// A GUI-side record of a vault change: what changed and the count, never a password.
    fn log_vault(&self, action: &str, passwords: usize) {
        let _ = self.engine.commands.send(Command::Log {
            level: "INFO",
            event: "archive_vault_changed",
            data: serde_json::json!({"action":action,"passwords":passwords,"vault":self.vault.trim()}),
        });
    }
    /// The Add password dialog and the confirmation before a password is removed.
    fn vault_prompts(&mut self, ctx: &egui::Context) {
        let path = PathBuf::from(self.vault.trim());
        let file = filename(&path);
        if let Some(add) = &mut self.vault_add {
            let (mut submit, mut cancel) = (false, false);
            let modal = egui::Modal::new(egui::Id::new("vault_add"))
                .frame(card().inner_margin(20))
                .show(ctx, |ui| {
                    ui.set_width(460.0);
                    ui.label(RichText::new("Add an archive password").size(16.0).strong());
                    ui.label(
                        RichText::new(format!(
                            "Tried on encrypted archives after no password, in list order. Saved in plain text in {file}. Spaces at the start and end are removed."
                        ))
                        .size(13.0)
                        .color(MUTED),
                    );
                    ui.add_space(6.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(ui.available_width(), 34.0),
                        egui::Layout::right_to_left(egui::Align::Center),
                        |ui| {
                            let toggle = egui::Button::new(RichText::new("👁").size(16.0))
                                .selected(add.show)
                                .min_size(Vec2::new(40.0, 34.0));
                            if tip(
                                ui.add(toggle),
                                if add.show { "Hide the password" } else { "Show the password while typing" },
                            )
                            .clicked()
                            {
                                add.show = !add.show;
                            }
                            let width = ui.available_width();
                            let field = ui.add_sized(
                                [width, 34.0],
                                egui::TextEdit::singleline(&mut add.text)
                                    .password(!add.show)
                                    .hint_text("Password")
                                    .vertical_align(egui::Align::Center),
                            );
                            if !add.focused {
                                field.request_focus();
                                add.focused = true;
                            }
                            if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                submit = true;
                            }
                        },
                    );
                    if let Some(error) = &add.error {
                        ui.label(RichText::new(error).size(12.0).color(RED));
                    }
                    ui.add_space(10.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let ready = !add.text.trim().is_empty();
                        if ui.add_enabled(ready, primary("➕ Add")).clicked() {
                            submit = true;
                        }
                        if ui.add(egui::Button::new("Cancel").min_size(Vec2::new(0.0, 42.0))).clicked() {
                            cancel = true;
                        }
                    });
                });
            // Escape or a click outside the window cancels.
            if !submit && modal.should_close() {
                cancel = true;
            }
            if submit && !add.text.trim().is_empty() {
                match vault::add(&path, &add.text) {
                    Ok(vault::Added::Added(count)) => {
                        let need = self.batch.as_ref().map_or(0, Session::need_password);
                        let hint = if need > 0 {
                            format!(
                                "Password #{count} added. Use Retry failed to try it on {need} archive{} that need{} a password.",
                                if need == 1 { "" } else { "s" },
                                if need == 1 { "s" } else { "" }
                            )
                        } else {
                            format!(
                                "Password #{count} added. It is tried on encrypted archives from the next extraction on."
                            )
                        };
                        self.vault_hint = Some((hint, false));
                        cancel = true;
                        self.log_vault("added", count);
                    }
                    Ok(vault::Added::Duplicate) => {
                        add.error = Some("This password is already in the vault.".into());
                    }
                    Err(error) => add.error = Some(format!("{error:#}")),
                }
            }
            if cancel {
                self.vault_add = None; // Drops the typed text.
                self.vault_view.invalidate();
            }
        }
        if let Some((index, shown)) = self.vault_remove {
            let mut choice = None;
            let modal = egui::Modal::new(egui::Id::new("vault_remove"))
                .frame(card().inner_margin(20))
                .show(ctx, |ui| {
                    ui.set_width(440.0);
                    ui.label(
                        RichText::new(format!("Remove password #{} from the vault?", index + 1))
                            .size(16.0)
                            .strong(),
                    );
                    ui.label(
                        RichText::new(format!(
                            "It is deleted from {file}. Archives that need it fail as Password required until it is added again."
                        ))
                        .size(13.0)
                        .color(MUTED),
                    );
                    ui.add_space(10.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(primary("Keep")).clicked() {
                            choice = Some(false);
                        }
                        let remove = egui::Button::new(RichText::new("🗑 Remove").strong().color(RED))
                            .min_size(Vec2::new(0.0, 42.0));
                        if ui.add(remove).clicked() {
                            choice = Some(true);
                        }
                    });
                });
            if choice.is_none() && modal.should_close() {
                choice = Some(false);
            }
            match choice {
                Some(true) => {
                    self.vault_remove = None;
                    match vault::remove(&path, index, shown) {
                        Ok(count) => {
                            self.vault_hint =
                                Some((format!("Password #{} removed.", index + 1), false));
                            self.log_vault("removed", count);
                        }
                        Err(error) => self.vault_hint = Some((format!("{error:#}"), true)),
                    }
                    self.vault_view.invalidate();
                }
                Some(false) => self.vault_remove = None,
                None => {}
            }
        }
    }
    /// Closing does not cancel a scheduled shutdown, so say so before the window goes.
    fn confirm_close(&self) -> bool {
        let Some(banner) = &self.pending_shutdown else {
            return true;
        };
        if banner.remaining().is_zero() {
            return true;
        }
        let answer = rfd::MessageDialog::new()
            .set_title("Shutdown is still scheduled")
            .set_description(format!(
                "Windows will still shut down at {} after Batch Mover closes.\n\nIf you start Batch Mover again before then, it shows the countdown and Cancel shutdown again.\n\nClose Batch Mover?",
                clock_time(banner.pending.deadline)
            ))
            .set_level(rfd::MessageLevel::Warning)
            .set_buttons(rfd::MessageButtons::YesNo)
            .show();
        answer == rfd::MessageDialogResult::Yes
    }
    fn actions(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("actions")
            .frame(
                egui::Frame::new()
                    .fill(PANEL)
                    .inner_margin(egui::Margin::symmetric(24, 16)),
            )
            .show(ctx, |ui| {
                if let Some((message, error)) = &self.notice {
                    egui::Frame::new()
                        .fill(if *error {
                            Color32::from_rgb(62, 33, 43)
                        } else {
                            CARD
                        })
                        .corner_radius(6)
                        .inner_margin(10)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new(message).color(if *error { RED } else { TEXT }));
                        });
                    ui.add_space(4.0);
                }
                let state = self.shown_state();
                let failed = self.batch.as_ref().map_or(0, Session::failed);
                let retryable = self.batch.as_ref().map_or(0, Session::retryable);
                let extracting = self.batch.as_ref().is_some_and(|s| s.extracting);
                let extraction_only = self.batch.as_ref().is_some_and(|s| s.archive_setup.is_some());
                let inventory_archives = self.can_edit()
                    .then(|| self.inventory().map(|scan| scan.archive_sets))
                    .flatten();
                let not_set_up = self.not_set_up();
                let failed_archives = self.batch.as_ref().map_or(0, |s| {
                    s.archives()
                        .filter(|j| matches!(j.state, JobState::Failed(_)))
                        .count()
                });
                let pausing = (state == Some(BatchState::Pausing)).then(|| {
                    let files: Vec<PausingFile> = self
                        .running_jobs()
                        .iter()
                        .map(|job| PausingFile {
                            name: filename(&job.input),
                            kind: job.kind,
                            step: job.step,
                            progress: self.file_progress(job),
                        })
                        .collect();
                    pausing_text(&files, self.combined_progress())
                });
                let (title, hint): (String, String) = match (pausing, state) {
                    (Some(text), _) => text,
                    (None, state) => match state {
                    Some(BatchState::Running) if extracting => (
                        "Extracting archives".into(),
                        "Pause waits for the current archive to finish.".into(),
                    ),
                    Some(BatchState::Paused) if extracting => (
                        "Extraction is paused".into(),
                        "Resume to extract the remaining archives, or edit the setup.".into(),
                    ),
                    Some(BatchState::Ready | BatchState::Finished) if not_set_up > 0 && inventory_archives.is_none() => (
                        if state == Some(BatchState::Ready) { "Review your queue" } else { "Batch finished" }.into(),
                        "Some files need a tool that is not set up. Set up tools, then Retry failed takes them; Start converts the rest.".into(),
                    ),
                    Some(BatchState::Ready) if failed_archives > 0 => (
                        "Review your queue".into(),
                        if extraction_only {
                            "Resolve the archive errors, then select Retry failed. All archives must be handled before Start batch is available."
                        } else {
                            "Some archives could not be extracted. Add missing passwords under Archive passwords, then select Retry failed."
                        }.into(),
                    ),
                    Some(BatchState::Finalizing) => (
                        "Finalizing output".into(),
                        "Publishing converted files and cleaning temporary data.".into(),
                    ),
                    Some(BatchState::Running) => (
                        "Batch in progress".into(),
                        "Pause finishes the files in progress first; Force stop discards them.".into(),
                    ),
                    Some(BatchState::Paused) => (
                        "Your queue is paused".into(),
                        "Resume from the next pending file, or edit the setup.".into(),
                    ),
                    Some(BatchState::Ready) => (
                        "Review your queue".into(),
                        "Check the destinations, then start your batch.".into(),
                    ),
                    Some(BatchState::Finished) if inventory_archives.is_none() => (
                        "Batch finished".into(),
                        "Review the results below. Failed jobs can be retried.".into(),
                    ),
                    _ if inventory_archives.is_some_and(|count| count > 0) => (
                        "Archives need extraction".into(),
                        "Extract the archives to Input before starting the batch.".into(),
                    ),
                    _ if inventory_archives == Some(0) => (
                        "Input scanned".into(),
                        "Start the batch when your Output folder and settings are ready.".into(),
                    ),
                    _ if self.folders_ready() => (
                        "Ready to scan".into(),
                        "Scan Input to list folders, archives and media.".into(),
                    ),
                    _ => (
                        "Ready when you are".into(),
                        "Choose your folders, then scan to preview the batch.".into(),
                    ),
                    },
                };
                let status = match state {
                    _ if inventory_archives.is_some_and(|count| count > 0) => AMBER,
                    _ if inventory_archives == Some(0) => BLUE,
                    Some(state) => batch_label(state, extracting).1,
                    None if self.folders_ready() => BLUE,
                    None => MUTED,
                };
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        // Not ui.horizontal: that reserves a full button height for one text line.
                        ui.allocate_ui_with_layout(
                            Vec2::new(ui.available_width(), 18.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                let (dot, _) =
                                    ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
                                ui.painter().circle_filled(dot.center(), 4.5, status);
                                // One line whatever the file name: a long one is cut, not
                                // wrapped, so the bar keeps its height.
                                ui.add(egui::Label::new(RichText::new(&title).strong()).truncate())
                                    .on_hover_text(&title);
                            },
                        );
                        ui.add(
                            egui::Label::new(RichText::new(&hint).size(12.0).color(MUTED))
                                .truncate(),
                        )
                        .on_hover_text(&hint);
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        self.batch_workflow_buttons(ui, state, inventory_archives, extraction_only);
                        if matches!(state, Some(BatchState::Running | BatchState::Pausing))
                            && tip(
                                ui.add_enabled(
                                    !self.pending && self.force_stop.is_none(),
                                    egui::Button::new(RichText::new("⏹ Force stop").color(AMBER)),
                                ),
                                FORCE_STOP_TIP,
                            )
                            .clicked()
                        {
                            let running: Vec<_> =
                                self.running_jobs().iter().map(|job| job.id).collect();
                            if !running.is_empty() {
                                self.force_stop = Some(running);
                            }
                        }
                        if matches!(state, Some(BatchState::Ready | BatchState::Paused))
                            && tip(
                                ui.add_enabled(!self.pending, egui::Button::new("✏ Edit setup")),
                                EDIT_SETUP_TIP,
                            )
                            .clicked()
                        {
                            self.send(Command::CloseQueue);
                        }
                        let retry_shown = matches!(
                            state,
                            Some(BatchState::Finished | BatchState::Paused)
                        ) && failed > 0
                            || state == Some(BatchState::Ready) && retryable > 0;
                        let replan = failed_archives > 0
                            && self.batch.as_ref().is_some_and(Session::replannable);
                        if retry_shown
                            && tip(
                                ui.add_enabled(
                                    !self.pending && retryable > 0,
                                    egui::Button::new("↻ Retry failed"),
                                ),
                                if replan {
                                    RETRY_ARCHIVES_TIP
                                } else if failed_archives > 0 {
                                    RETRY_LATE_TIP
                                } else {
                                    RETRY_FAILED_TIP
                                },
                            )
                            .clicked()
                        {
                            self.sync_batch_tools();
                            self.send(Command::RetryFailed);
                            self.vault_hint = None; // "Use Retry failed…" is done.
                        }
                        if not_set_up > 0
                            && matches!(
                                state,
                                Some(BatchState::Ready | BatchState::Finished | BatchState::Paused)
                            )
                            && ui
                                .add_enabled(!self.pending, egui::Button::new("🛠 Set up tools"))
                                .on_hover_text("Download or locate the missing tool, then Retry failed.")
                                .clicked()
                        {
                            self.open_tools("not_set_up");
                        }
                        // The setup column is locked while a queue exists, so offer the output
                        // folder here once there is something to look at.
                        if matches!(state, Some(BatchState::Finished | BatchState::Paused))
                            && let Some(output) =
                                self.batch.as_ref().map(|s| s.config.output.clone())
                            && ui
                                .add_enabled(
                                    output.is_dir(),
                                    egui::Button::new(RichText::new("🗁").size(17.0))
                                        .min_size(Vec2::new(42.0, 34.0)),
                                )
                                .on_hover_text("Open output folder")
                                .on_disabled_hover_text("The output folder does not exist.")
                                .clicked()
                            && let Err(error) = open_folder(&output)
                        {
                            self.notice =
                                Some((format!("Cannot open {}: {error}", display_path(&output)), true));
                        }
                        if self.can_edit()
                            && self.checkpoint.is_file()
                            && ui.button("Restore queue").clicked()
                        {
                            self.restore();
                        }
                        if self.pending {
                            ui.spinner();
                        }
                    });
                });
            });
    }
    /// Force stop discards work, so it asks first, naming the file. The window is in-app,
    /// so conversion and repaints continue while it is open.
    fn batch_workflow_buttons(
        &mut self,
        ui: &mut egui::Ui,
        state: Option<BatchState>,
        inventory_archives: Option<usize>,
        extraction_only: bool,
    ) {
        if let Some(archive_count) = inventory_archives {
            if archive_count > 0 {
                if ui
                    .add_enabled(
                        !self.archived_originals.trim().is_empty(),
                        primary("Extract archives"),
                    )
                    .on_disabled_hover_text("Choose an Archived originals folder.")
                    .clicked()
                {
                    self.extract_archives();
                }
                ui.add_enabled(false, egui::Button::new("Start batch"))
                    .on_disabled_hover_text("Extract all archives in Input first.");
            } else if ui
                .add_enabled(!self.output.trim().is_empty(), primary("Start batch"))
                .on_disabled_hover_text("Choose an Output folder.")
                .clicked()
            {
                self.start_batch();
            }
            if ui.button("Scan input").clicked() {
                self.scan_input();
            }
            return;
        }
        if extraction_only && state == Some(BatchState::Ready) {
            ui.add_enabled(false, primary("Start batch"))
                .on_disabled_hover_text("Retry the failed archives first.");
            return;
        }
        let action = Primary::of(state, self.can_edit());
        let enabled =
            action.enabled() && !self.pending && (action != Primary::Scan || self.folders_ready());
        if tip(
            ui.add_enabled(enabled, primary(action.label())),
            action.tooltip(),
        )
        .clicked()
        {
            match action {
                Primary::Scan => self.scan_input(),
                Primary::Start | Primary::Resume => self.send(Command::Resume),
                Primary::Pause => self.send(Command::Pause),
                Primary::Pausing | Primary::Wait => {}
            }
        }
    }

    fn force_stop_prompt(&mut self, ctx: &egui::Context) {
        let Some(asked) = self.force_stop.clone() else {
            return;
        };
        let running = self.running_jobs();
        let running_ids: Vec<uuid::Uuid> = running.iter().map(|job| job.id).collect();
        let question = match running[..] {
            [] => None,
            [job] => {
                let (text, detail) =
                    force_stop_question(&filename(&job.input), job.step, self.file_progress(job));
                // An archive restarts from scratch too, but what is lost is its partial folder.
                let detail = if job.kind == Kind::Archive {
                    "Its partly extracted folder is removed, and the archive is extracted again from the start when you resume."
                } else {
                    detail
                };
                Some((text, detail.to_owned()))
            }
            ref many => {
                let names: Vec<String> = many.iter().map(|job| filename(&job.input)).collect();
                Some(force_stop_many(&names))
            }
        };
        let keep = match running.first().map(|job| job.kind) {
            Some(Kind::Copy) => "Keep copying",
            Some(Kind::Archive) => "Keep extracting",
            _ => "Keep converting",
        };
        let mut choice = None;
        if let Some((question, detail)) = &question {
            let modal = egui::Modal::new(egui::Id::new("force_stop_confirm"))
                .frame(card().inner_margin(20))
                .show(ctx, |ui| {
                    ui.set_width(440.0);
                    ui.label(RichText::new(question).size(16.0).strong());
                    ui.label(RichText::new(detail).size(13.0).color(MUTED));
                    ui.add_space(10.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(primary(keep)).clicked() {
                            choice = Some(false);
                        }
                        let stop =
                            egui::Button::new(RichText::new("⏹ Force stop").strong().color(AMBER))
                                .min_size(Vec2::new(0.0, 42.0));
                        if ui.add(stop).clicked() {
                            choice = Some(true);
                        }
                    });
                });
            // Escape or a click outside the window keeps converting.
            if choice.is_none() && modal.should_close() {
                choice = Some(false);
            }
        }
        match force_stop_outcome(&asked, &running_ids, choice) {
            Prompt::Open => {}
            Prompt::Keep => self.force_stop = None,
            Prompt::Stop => {
                self.force_stop = None;
                self.send(Command::StopAndRequeue);
            }
            Prompt::Gone => {
                self.force_stop = None;
                let names: Vec<String> = self.batch.as_ref().map_or(Vec::new(), |s| {
                    s.jobs
                        .iter()
                        .filter(|j| asked.contains(&j.id))
                        .map(|job| filename(&job.input))
                        .collect()
                });
                let text = match &names[..] {
                    [name] => format!(
                        "{name} finished before Force stop was confirmed. Nothing was stopped."
                    ),
                    _ => "The files finished before Force stop was confirmed. Nothing was stopped."
                        .to_owned(),
                };
                self.notice = Some((text, false));
            }
        }
    }
    fn workspace(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(BG).inner_margin(24))
            .show(ctx, |ui| {
                let inventory = self.can_edit().then(|| self.inventory()).flatten();
                let extracting = self.batch.as_ref().is_some_and(|s| s.extracting);
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.heading(if inventory.is_some() {
                            "Input inventory"
                        } else if extracting {
                            "Archive extraction"
                        } else {
                            "Conversion queue"
                        });
                        ui.label(
                            RichText::new(if inventory.is_some() {
                                "Files and folders currently in Input."
                            } else if extracting {
                                "Follow each archive and open it for destination or error details."
                            } else {
                                "Every file, destination, and result in one place."
                            })
                            .color(MUTED)
                            .size(13.0),
                        );
                    });
                });
                ui.add_space(12.0);
                if let Some(inventory) = inventory {
                    Self::inventory_summary(ui, inventory);
                    return;
                }
                let total = self.batch.as_ref().map_or(0, |s| s.jobs.len());
                let failed = self.batch.as_ref().map_or(0, Session::failed);
                // The summary counts archives while they are extracted and files after that;
                // a failed archive needs attention either way.
                let counted = |state: Option<&JobState>| {
                    self.batch.as_ref().map_or(0, |s| {
                        s.jobs
                            .iter()
                            .filter(|j| (j.kind == Kind::Archive) == extracting)
                            .filter(|j| {
                                state.is_none_or(|state| match state {
                                    JobState::Failed(_) => matches!(j.state, JobState::Failed(_)),
                                    state => j.state == *state,
                                })
                            })
                            .count()
                    })
                };
                let queued = counted(None);
                let completed = counted(Some(&JobState::Completed));
                // With nothing scanned the counters are all zero and the tab counts say the
                // same thing, so the summary row only appears once there is a queue.
                if total > 0 {
                    ui.columns(3, |cols| {
                        let label = if extracting {
                            "ARCHIVES TO EXTRACT"
                        } else {
                            "FILES IN QUEUE"
                        };
                        metric(&mut cols[0], label, queued, BLUE);
                        metric(&mut cols[1], "COMPLETED", completed, GREEN);
                        metric(
                            &mut cols[2],
                            "NEEDS ATTENTION",
                            failed,
                            if failed > 0 { AMBER } else { MUTED },
                        );
                    });
                    ui.add_space(12.0);

                    let staged = counted(Some(&JobState::Staged));
                    let done = completed + staged + counted(Some(&JobState::Failed(String::new())));
                    let running = self.running_job();
                    let live = running.and_then(|job| self.live_progress(job));
                    // Count the encoded or copied share of the files in flight, so long
                    // encodes and copies move the bar.
                    let partial: f32 = self
                        .running_jobs()
                        .iter()
                        .filter_map(|job| self.file_progress(job))
                        .sum();
                    let progress = (done as f32 + partial) / queued.max(1) as f32;
                    ui.add(
                        egui::ProgressBar::new(progress)
                            .fill(BLUE)
                            .desired_height(6.0),
                    );
                    let folders = self.batch.as_ref().map_or(0, |s| s.folders.len());
                    // Between two files the last one stays named, so the line never blinks.
                    let current = self.current_job();
                    let mut show_current = None;
                    ui.horizontal(|ui| {
                        let mut text = if extracting {
                            format!("{done} of {queued} archives extracted or failed")
                        } else {
                            format!("{done} of {queued} processed · {staged} awaiting finalization")
                        };
                        if folders > 0 {
                            text.push_str(&format!(" · {folders} empty folder(s) to create"));
                        }
                        let skipped = self.batch.as_ref().map_or(&[][..], |s| &s.skipped[..]);
                        ui.label(RichText::new(text).size(12.0).color(MUTED));
                        if let Some(note) = skipped_note(skipped) {
                            let paths: Vec<_> =
                                skipped.iter().take(20).map(|p| display_path(p)).collect();
                            ui.label(RichText::new(format!("· {note}")).size(12.0).color(MUTED))
                                .on_hover_text(format!(
                                    "Not copied:\n{}{}",
                                    paths.join("\n"),
                                    if skipped.len() > paths.len() {
                                        "\n…"
                                    } else {
                                        ""
                                    }
                                ));
                        }
                        if let Some((job, current)) = current {
                            let doing = match current.step {
                                Step::Convert if current.kind == Kind::Copy => "Now copying",
                                Step::Convert if current.kind == Kind::Archive => "Now extracting",
                                Step::Convert => "Now converting",
                                Step::Metadata => "Restoring recording date",
                            };
                            let in_flight = self.running_jobs();
                            let mut text = if in_flight.len() > 1 {
                                // Several images or copies: how many, the limit, the latest.
                                let verb = if current.kind == Kind::Copy {
                                    "Copying"
                                } else {
                                    "Converting"
                                };
                                let mode = match self.limit {
                                    Some((limit, true)) => format!(" · auto (limit {limit})"),
                                    Some((limit, false)) => format!(" · limit {limit}"),
                                    None => String::new(),
                                };
                                format!(
                                    "{verb} {} files{mode} · {}",
                                    in_flight.len(),
                                    filename(&job.input)
                                )
                            } else {
                                format!("{doing}: {}", filename(&job.input))
                            };
                            if let Some(p) = live {
                                text.push_str(&format!(" · {}", progress_text(&p)));
                            }
                            let hover = if in_flight.len() > 1 {
                                in_flight
                                    .iter()
                                    .map(|j| filename(&j.input))
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            } else {
                                display_path(&job.input)
                            };
                            // Leave room for Show current right after the text.
                            let width = (ui.available_width() - 120.0).max(60.0);
                            ui.allocate_ui_with_layout(
                                Vec2::new(width, 18.0),
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    spinner(ui, self.spinning());
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(text).size(12.0).color(BLUE),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(hover);
                                },
                            );
                            let show = egui::Button::new(
                                RichText::new("Show current").size(12.0).color(BLUE),
                            )
                            .small();
                            if tip(ui.add(show), SHOW_CURRENT_TIP).clicked() {
                                show_current = Some(job.id);
                            }
                        }
                    });
                    if let Some(id) = show_current {
                        self.show_current(id);
                    }
                    ui.add_space(8.0);
                }
                // Global counts, whichever group is open.
                let tabs: &[(Filter, &str)] = if extracting {
                    if matches!(self.filter, Filter::Images | Filter::Videos) {
                        self.filter = Filter::All;
                    }
                    &[(Filter::All, "All archives"), (Filter::Failed, "Failed")]
                } else {
                    &[
                        (Filter::All, "All files"),
                        (Filter::Images, "Images"),
                        (Filter::Videos, "Videos"),
                        (Filter::Failed, "Failed"),
                    ]
                };
                card().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    // Fill the rest of the panel instead of leaving a dead band below the card.
                    ui.set_min_height(ui.available_height());
                    ui.horizontal(|ui| {
                        for &(filter, name) in tabs {
                            let n = self.overview.total(filter);
                            let mut text = egui::text::LayoutJob::default();
                            RichText::new(format!("{name}  ")).append_to(
                                &mut text,
                                ui.style(),
                                egui::FontSelection::Default,
                                egui::Align::Center,
                            );
                            RichText::new(n.to_string())
                                .size(12.0)
                                .color(if filter == Filter::Failed && n > 0 {
                                    AMBER
                                } else {
                                    MUTED
                                })
                                .append_to(
                                    &mut text,
                                    ui.style(),
                                    egui::FontSelection::Default,
                                    egui::Align::Center,
                                );
                            ui.selectable_value(&mut self.filter, filter, text);
                        }
                    });
                    ui.add_space(4.0);
                    ui.separator();
                    ui.add_space(4.0);
                    if total == 0 {
                        self.empty_state(ui);
                    } else {
                        self.queue(ui);
                    }
                });
            });
    }
    fn inventory_summary(ui: &mut egui::Ui, inventory: &input::Inventory) {
        ui.columns(4, |cols| {
            metric(
                &mut cols[0],
                "ARCHIVE SETS",
                inventory.archive_sets,
                if inventory.archive_sets > 0 {
                    AMBER
                } else {
                    MUTED
                },
            );
            metric(
                &mut cols[1],
                "TOP-LEVEL FOLDERS",
                inventory.top_level_folders,
                BLUE,
            );
            metric(&mut cols[2], "IMAGES", inventory.images, BLUE);
            metric(&mut cols[3], "VIDEOS", inventory.videos, BLUE);
        });
        ui.add_space(8.0);
        ui.label(
            RichText::new(format!(
                "Images {} · Videos {}",
                archive::size(inventory.image_bytes),
                archive::size(inventory.video_bytes),
            ))
            .color(MUTED),
        );
        if inventory.archive_sets > 0 {
            ui.label(
                RichText::new("Media inside archives will be counted after extraction.")
                    .color(AMBER),
            );
        }
        ui.separator();
        let row_height = ui.text_style_height(&egui::TextStyle::Body);
        egui::ScrollArea::vertical()
            .id_salt("input_inventory")
            .show_rows(ui, row_height, inventory.entries.len(), |ui, rows| {
                for path in &inventory.entries[rows] {
                    let text = display_path(path);
                    ui.add(egui::Label::new(&text).truncate())
                        .on_hover_text(&text);
                }
            });
    }

    fn archive_prompt(&mut self, ctx: &egui::Context) {
        if !self.archive_prompt {
            return;
        }
        let Some(count) = self.inventory().map(|inventory| inventory.archive_sets) else {
            self.archive_prompt = false;
            return;
        };
        let mut choice = None;
        let modal = egui::Modal::new(egui::Id::new("archives_detected"))
            .frame(card().inner_margin(20))
            .show(ctx, |ui| {
                ui.set_width(440.0);
                ui.label(RichText::new(format!("Archive sets found in Input: {count}")).size(16.0).strong());
                ui.label("Extract the archives before starting the batch. The extracted folders stay in Input and the original archives move to Archived originals.");
                check(ui, &mut self.start_after_extract, "Start batch after extraction")
                    .on_hover_text(START_AFTER_EXTRACT_TIP);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Later").clicked() {
                        choice = Some(false);
                    }
                    if ui.add_enabled(!self.archived_originals.trim().is_empty(), primary("Extract archives")).clicked() {
                        choice = Some(true);
                    }
                });
            });
        if choice.is_some() || modal.should_close() {
            self.archive_prompt = false;
        }
        if choice == Some(true) {
            self.extract_archives();
        }
    }

    fn empty_state(&mut self, ui: &mut egui::Ui) {
        let ready = self.folders_ready();
        let missing_source =
            !self.input.trim().is_empty() && !Path::new(self.input.trim()).is_dir();
        let height = (ui.available_height() - 20.0).max(180.0);
        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width(), height),
            egui::Layout::top_down(egui::Align::Center),
            |ui| {
                ui.add_space((height * 0.22).clamp(15.0, 80.0));
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(62.0), egui::Sense::hover());
                ui.painter()
                    .rect_filled(rect, 14, Color32::from_rgb(31, 49, 74));
                for (x, y) in [(0., 0.), (1., 0.), (0., 1.), (1., 1.)] {
                    let tile = egui::Rect::from_min_size(
                        rect.min + Vec2::new(15. + x * 18., 15. + y * 18.),
                        Vec2::splat(13.),
                    );
                    ui.painter().rect_filled(
                        tile,
                        3,
                        if x == 1. && y == 1. { GREEN } else { BLUE },
                    );
                }
                ui.add_space(14.0);
                let (title, hint) = if ready {
                    (
                        "Folders are set",
                        "Scan Input to list folders, archives and media.",
                    )
                } else if missing_source {
                    (
                        "Source folder not found",
                        "Pick an existing source folder on the left.",
                    )
                } else {
                    (
                        "Your next batch starts here",
                        "Choose a source and destination on the left.",
                    )
                };
                ui.label(RichText::new(title).size(22.0).strong());
                ui.label(RichText::new(hint).color(if missing_source { AMBER } else { MUTED }));
                ui.label(
                    RichText::new("Scan first. Review the queue. Convert when you're ready.")
                        .color(MUTED)
                        .size(13.0),
                );
                if ready {
                    ui.add_space(16.0);
                    let enabled = self.can_edit() && !self.pending;
                    if ui.add_enabled(enabled, primary("Scan input")).clicked() {
                        self.scan_input();
                    }
                }
                ui.add_space(20.0);
                ui.horizontal_wrapped(|ui| {
                    ui.add_space((ui.available_width() - 440.0).max(0.0) / 2.0);
                    let current = if ready { 1 } else { 0 };
                    for (index, (number, label)) in [
                        ("01", "Choose folders"),
                        ("02", "Review files"),
                        ("03", "Start batch"),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        if index < current {
                            badge(ui, "✔", GREEN);
                            ui.label(RichText::new(label).size(12.0).color(GREEN));
                        } else if index == current {
                            badge(ui, number, BLUE);
                            ui.label(RichText::new(label).size(12.0).strong());
                        } else {
                            badge(ui, number, MUTED);
                            ui.label(RichText::new(label).size(12.0).color(MUTED));
                        }
                    }
                });
            },
        );
    }
    /// Open the group of the running job and select it, from Show current. A tab that hides
    /// it switches to All files.
    fn show_current(&mut self, id: uuid::Uuid) {
        let Some(batch) = &self.batch else {
            return;
        };
        let Some(index) = batch.jobs.iter().position(|j| j.id == id) else {
            return;
        };
        let Some(group) = self.overview.of_job.get(index) else {
            return;
        };
        self.nav.open(self.overview.groups[*group].key.clone());
        if !self.filter.matches(&batch.jobs[index]) {
            self.filter = Filter::All;
        }
        self.selected = Some(id);
        self.scroll_to = Some(id);
    }
    /// The overview of the groups, or the files of the open group.
    fn queue(&mut self, ui: &mut egui::Ui) {
        let live = &self.progress;
        let spinning = self.spinning();
        let Some(batch) = &self.batch else {
            return;
        };
        let overview = &self.overview;
        let activity = &self.activity;
        let filter = self.filter;
        let heading = if batch.extracting {
            "Archives"
        } else {
            "All folders"
        };
        let Some(open) = self.nav.current().and_then(|key| overview.find(key)) else {
            let shown = overview.groups.iter().filter(|g| g.visible(filter)).count();
            ui.horizontal(|ui| {
                ui.label(RichText::new(heading).strong());
                ui.label(
                    RichText::new(if batch.extracting {
                        format!(
                            "{shown} {}",
                            if shown == 1 { "archive" } else { "archives" }
                        )
                    } else {
                        format!(
                            "{shown} {} · open one to see its files",
                            if shown == 1 { "group" } else { "groups" }
                        )
                    })
                    .size(12.0)
                    .color(MUTED),
                );
            });
            let list_height = (ui.available_height() - 60.0).max(120.0);
            let shown = Shown {
                batch,
                overview,
                activity,
                filter,
                live,
                spinning,
            };
            if let Some(key) = group_list(ui, &shown, list_height) {
                self.nav.open(key);
            }
            ui.add_space(8.0);
            ui.separator();
            ui.label(
                RichText::new(if batch.extracting {
                    "Open an archive and select it to see its details."
                } else {
                    "Open a folder to see its files. Select a file there for its full destination or error details."
                })
                .size(12.0)
                .color(MUTED),
            );
            return;
        };
        let group = &overview.groups[open];
        // The header describes the whole group; the tab filters only the list below it.
        let status = activity.status(open, group, batch, Filter::All);
        let active = activity.is_active(open);
        let extracting = group.archive.and_then(|i| live_fraction(batch, live, i));
        let mut back = false;
        ui.horizontal(|ui| {
            let crumb =
                egui::Button::new(RichText::new(format!("‹ {heading}")).color(BLUE)).frame(false);
            if ui
                .add(crumb)
                .on_hover_text("Back to the list (Esc or the mouse back button)")
                .clicked()
            {
                back = true;
            }
            ui.label(RichText::new("/").color(MUTED));
            let (kind, color) = group_badge(group.kind);
            badge(ui, kind, color);
            let name_width = (ui.available_width() - 170.0).max(80.0);
            ui.allocate_ui_with_layout(
                Vec2::new(name_width, 24.0),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.add(
                        egui::Label::new(RichText::new(&group.name).size(16.0).strong()).truncate(),
                    );
                },
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (label, color) = status_chip(status, extracting);
                badge(ui, &label, color);
                spinner(ui, spinning && active);
            });
        });
        let all = group.counts(Filter::All);
        let shown: Vec<&Job> = group
            .filtered(batch, filter)
            .map(|i| &batch.jobs[i])
            .collect();
        let mut summary = if all.total > 0 {
            format!("{}/{}", all.done(), all.total)
        } else {
            "No files yet".to_owned()
        };
        let failed_files = if matches!(status, Status::ArchiveFailed(_)) {
            0
        } else {
            all.failed
        };
        if failed_files > 0 {
            summary.push_str(&format!(" · {failed_files} failed"));
        }
        if filter != Filter::All {
            summary.push_str(&format!(" · {} in this view", shown.len()));
        }
        ui.horizontal(|ui| {
            ui.label(RichText::new(summary).size(12.0).strong());
            ui.add(
                egui::Label::new(RichText::new(&group.preview).size(12.0).color(MUTED)).truncate(),
            );
        });
        if back {
            self.nav.back();
            return;
        }
        if shown.is_empty() {
            ui.add_space(30.0);
            ui.label(RichText::new("No files in this view.").color(MUTED));
            ui.add_space(30.0);
            return;
        }
        let list_height = (ui.available_height() - 125.0).max(120.0);
        let row_height = 64.0;
        let mut area = egui::ScrollArea::vertical()
            .id_salt(("job_list", &group.key))
            .scroll_source(MOUSE_SCROLL)
            .max_height(list_height);
        if let Some(id) = self.scroll_to.take()
            && let Some(row) = shown.iter().position(|j| j.id == id)
        {
            // Centre the row; rows outside the view are not laid out, so scroll by offset.
            let stride = row_height + ui.spacing().item_spacing.y;
            area = area.vertical_scroll_offset(
                (row as f32 * stride - (list_height - row_height) / 2.0).max(0.0),
            );
        }
        let jobs = shown;
        let current = activity.current().map(|c| c.job).filter(|_| spinning);
        area.show_rows(ui, row_height, jobs.len(), |ui, range| {
            for i in range {
                let job = jobs[i];
                let selected = self.selected == Some(job.id);
                let response = egui::Frame::new()
                    .fill(if selected {
                        Color32::from_rgb(30, 48, 72)
                    } else if i % 2 == 0 {
                        PANEL
                    } else {
                        CARD
                    })
                    .corner_radius(6)
                    .inner_margin(10)
                    .show(ui, |ui| {
                        ui.set_width((ui.available_width() - 2.0).max(0.0));
                        ui.horizontal(|ui| {
                            let (kind, color) = kind_badge(job.kind);
                            badge(ui, kind, color);
                            // A fixed column with room for the spinner, so the statuses line
                            // up and never move as a file starts or ends.
                            let name_width = (ui.available_width() - 160.0).max(120.0);
                            ui.allocate_ui_with_layout(
                                Vec2::new(name_width, 40.0),
                                egui::Layout::top_down(egui::Align::Min),
                                |ui| {
                                    ui.set_min_width(name_width);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(filename(&job.input)).strong(),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(display_path(&job.input));
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(destination_line(job))
                                                .size(12.0)
                                                .color(MUTED),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(display_path(&job.output));
                                },
                            );
                            // Every file in flight turns, and the last one between two files.
                            let running = job.state == JobState::Running;
                            spinner(ui, spinning && (running || current == Some(job.id)));
                            let (label, color) = job_label(job);
                            match live.get(&job.id).filter(|_| running) {
                                Some(p) => {
                                    let response = badge(
                                        ui,
                                        &format!("{label} {}", percent(p.fraction())),
                                        color,
                                    );
                                    response.on_hover_text(progress_text(p));
                                }
                                None => {
                                    badge(ui, label, color);
                                }
                            }
                        });
                    })
                    .response
                    .interact(egui::Sense::click());
                if response.clicked() {
                    self.selected = Some(job.id);
                }
            }
        });
        ui.add_space(8.0);
        ui.separator();
        // Details only for a file of the open group; another group's selection waits.
        let selected = batch
            .jobs
            .iter()
            .position(|j| Some(j.id) == self.selected)
            .filter(|&i| overview.of_job.get(i) == Some(&open))
            .map(|i| &batch.jobs[i]);
        if let Some(job) = selected {
            ui.label(
                RichText::new("FILE DETAILS")
                    .size(11.0)
                    .color(MUTED)
                    .strong(),
            );
            let origin = job
                .archive
                .and_then(|id| batch.jobs.iter().find(|a| a.id == id));
            let (from, to) = match (job.kind, origin) {
                (Kind::Archive, _) => (
                    format!("Archive  {}", display_path(&job.input)),
                    format!("Into       {}", display_path(&job.output)),
                ),
                // Name the archive and the path inside it, not the workspace folder.
                (_, Some(archive)) => (
                    format!(
                        "From  {} › {}",
                        filename(&archive.input),
                        job.input
                            .strip_prefix(&archive.staging)
                            .unwrap_or(&job.input)
                            .display()
                    ),
                    format!("To       {}", display_path(&job.output)),
                ),
                _ => (
                    format!("From  {}", display_path(&job.input)),
                    format!("To       {}", display_path(&job.output)),
                ),
            };
            ui.add(egui::Label::new(from).truncate())
                .on_hover_text(display_path(&job.input));
            ui.add(egui::Label::new(to).truncate())
                .on_hover_text(display_path(&job.output));
            if !job.volumes.is_empty() {
                let names: Vec<_> = std::iter::once(&job.input)
                    .chain(&job.volumes)
                    .map(|p| filename(p))
                    .collect();
                ui.add(
                    egui::Label::new(
                        RichText::new(format!("{} volumes: {}", names.len(), names.join(", ")))
                            .size(12.0)
                            .color(MUTED),
                    )
                    .truncate(),
                );
            }
            if job.kind == Kind::Archive && job.state == JobState::Completed {
                let text = if job.attempts > 1 {
                    format!(
                        "Extracted with a vault password (attempt {}) into the temporary workspace. Its files are listed in the queue.",
                        job.attempts
                    )
                } else {
                    "Extracted into the temporary workspace. Its files are listed in the queue."
                        .to_owned()
                };
                ui.label(RichText::new(text).size(12.0).color(MUTED));
            }
            if let (Kind::Archive, JobState::Failed(_), Some(line)) =
                (job.kind, &job.state, attempts_line(job))
            {
                ui.label(RichText::new(line).size(12.0).strong().color(AMBER));
            }
            if job.state == JobState::Pending && job.step == Step::Metadata {
                ui.label(
                    RichText::new("Encoded. Only its recording date is still to be restored.")
                        .size(12.0)
                        .color(MUTED),
                );
            }
            if let JobState::Failed(error) = &job.state {
                egui::ScrollArea::vertical()
                    .id_salt("job_error")
                    .scroll_source(MOUSE_SCROLL)
                    .max_height(75.0)
                    .show(ui, |ui| {
                        ui.label(RichText::new(error).color(RED).size(12.0));
                    });
            }
        } else {
            ui.label(
                RichText::new("Select a file to inspect its full destination or error details.")
                    .size(12.0)
                    .color(MUTED),
            );
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.receive(ctx);
        self.poll_tools();
        if ctx.input(|i| i.viewport().close_requested()) && !self.closing {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if self.confirm_close() {
                // Written before the engine stops, so the save is still logged.
                if let Some(saved) = self.remembered.flush() {
                    self.report_save(saved);
                }
                self.send(Command::Shutdown);
            }
        }
        ctx.request_repaint_after(Duration::from_millis(100));
        // Esc and the mouse back button leave an open group, unless a dialog or a text
        // field has them (checked before this frame's widgets take the key).
        let dialog = self.force_stop.is_some()
            || self.archive_prompt
            || self.vault_add.is_some()
            || self.vault_remove.is_some()
            || self.tools.open
            || self.tools.prompt.is_some();
        let back = ctx.input(|i| {
            i.pointer.button_pressed(egui::PointerButton::Extra1)
                || (i.key_pressed(egui::Key::Escape) && i.modifiers.is_none())
        });
        if back && !dialog && !ctx.wants_keyboard_input() {
            self.nav.back();
        }
        self.header(ctx);
        self.shutdown_banner(ctx);
        self.actions(ctx);
        self.settings(ctx);
        self.workspace(ctx);
        self.archive_prompt(ctx);
        self.force_stop_prompt(ctx);
        self.vault_prompts(ctx);
        self.tools_prompt(ctx);
        self.tools_window(ctx);
        self.track_settings(ctx);
    }
    /// Closing normally flushes the settings before the engine stops (`update`); this covers
    /// any other way out.
    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        self.remembered.flush();
    }
}

/// Keep `open` equal to whether the section is open now (a click on its header toggles it).
fn follow_open<R>(ui: &egui::Ui, header: &egui::CollapsingResponse<R>, open: &mut bool) {
    if let Some(state) =
        egui::collapsing_header::CollapsingState::load(ui.ctx(), header.header_response.id)
    {
        *open = state.is_open();
    }
}

/// The window as `settings.json` remembers it: position and size of the normal window; while
/// maximized only the flag changes, so restoring it returns to the earlier size. `None` while
/// minimized or before the window has a position.
fn current_window(ctx: &egui::Context, last: Option<settings::Window>) -> Option<settings::Window> {
    let scale = ctx.pixels_per_point();
    ctx.input(|i| {
        let viewport = i.viewport();
        if viewport.minimized == Some(true) {
            return None;
        }
        if viewport.maximized == Some(true) {
            let last = last.unwrap_or_default();
            return Some(settings::Window {
                maximized: true,
                ..last
            });
        }
        let outer = viewport.outer_rect?;
        let inner = viewport.inner_rect?;
        Some(settings::Window {
            x: (outer.min.x * scale).round() as i32,
            y: (outer.min.y * scale).round() as i32,
            width: inner.width().round(),
            height: inner.height().round(),
            maximized: false,
        })
    })
}

/// One `settings_loaded` record per launch, after `settings_corrupt` when the file was set
/// aside. Paths only; settings hold no secrets.
/// The vault a restored queue uses instead of the one it recorded: a queue scanned before
/// installer-ready paths with the default vault beside the app (`legacy`) uses its copy in
/// the data folder (`default`) once that exists, so a password added while the queue is
/// shown lands where new scans read it. `None` keeps the recorded vault.
fn restored_vault(recorded: &Path, legacy: &Path, default: &Path) -> Option<PathBuf> {
    let recorded = settings::plain(&recorded.to_string_lossy());
    (recorded == legacy && default != legacy && default.is_file()).then(|| default.to_path_buf())
}
/// Where this launch reads and writes, and the one-time copies from former locations.
fn log_locations(engine: &Engine, l: &Locations) {
    let _ = engine.commands.send(Command::Log {
        level: "INFO",
        event: "app_locations",
        data: serde_json::json!({
            "root": l.root, "development": l.development, "data": l.data,
            "checkpoint": l.checkpoint, "settings": l.settings, "vault": l.vault,
            "presets": l.presets, "preset": l.preset,
        }),
    });
    for m in &l.migrations {
        let _ = engine.commands.send(Command::Log {
            level: if m.error.is_some() { "WARN" } else { "INFO" },
            event: m.event(),
            data: serde_json::json!({"from": m.from, "to": m.to, "error": m.error}),
        });
    }
}
fn log_settings_loaded(engine: &Engine, loaded: &settings::Loaded, paths: &settings::Paths) {
    let s = &loaded.settings.setup;
    let overrides: Vec<&str> = [
        ("preset", s.preset.is_some()),
        ("vault", s.vault.is_some()),
        ("handbrake", s.tools.handbrake.is_some()),
        ("sevenzip", s.tools.sevenzip.is_some()),
    ]
    .into_iter()
    .filter_map(|(name, set)| set.then_some(name))
    .collect();
    let missing: Vec<serde_json::Value> = paths
        .missing
        .iter()
        .map(|(label, path)| serde_json::json!({"setting":label,"path":path}))
        .collect();
    if let Some(problem) = &loaded.problem {
        let _ = engine.commands.send(Command::Log {
            level: "WARN",
            event: "settings_corrupt",
            data: serde_json::json!({
                "path": loaded.path,
                "error": problem.error,
                "moved_to": problem.moved_to.as_ref().ok(),
                "move_error": problem.moved_to.as_ref().err(),
                "saving": loaded.writable(),
            }),
        });
    }
    let _ = engine.commands.send(Command::Log {
        level: if missing.is_empty() { "INFO" } else { "WARN" },
        event: "settings_loaded",
        data: serde_json::json!({
            "path": loaded.path,
            "existed": loaded.existed && loaded.problem.is_none(),
            "file_version": loaded.file_version,
            "overrides": overrides,
            "missing_overrides": missing,
            "window": loaded.settings.window,
        }),
    });
}

fn card() -> egui::Frame {
    egui::Frame::new()
        .fill(CARD)
        .corner_radius(10)
        .stroke(egui::Stroke::new(1.0_f32, LINE))
        .inner_margin(14)
}
/// A card that always spans the full column width, regardless of how wide its content is.
fn full_card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    card()
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}
/// Checkbox with a visible outline on the dark card background and an accent fill when checked.
fn check(ui: &mut egui::Ui, value: &mut bool, label: &str) -> egui::Response {
    ui.scope(|ui| {
        let (fill, outline) = if *value {
            (BLUE.gamma_multiply(0.25), BLUE)
        } else {
            (BG, Color32::from_rgb(96, 118, 148))
        };
        let mark = egui::Stroke::new(2.0_f32, BLUE);
        let widgets = &mut ui.visuals_mut().widgets;
        for state in [
            &mut widgets.inactive,
            &mut widgets.hovered,
            &mut widgets.active,
        ] {
            state.bg_fill = fill;
            state.weak_bg_fill = fill;
            state.fg_stroke = mark;
        }
        widgets.inactive.bg_stroke = egui::Stroke::new(1.5_f32, outline);
        widgets.hovered.bg_stroke = egui::Stroke::new(1.5_f32, BLUE);
        ui.checkbox(value, label)
    })
    .inner
}
/// Muted description aligned with a checkbox label, directly under that checkbox.
fn check_hint(ui: &mut egui::Ui, text: &str) {
    let indent = ui.spacing().icon_width + ui.spacing().icon_spacing;
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), 16.0),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.add_space(indent);
            ui.label(RichText::new(text).size(12.0).color(MUTED));
        },
    );
    ui.add_space(4.0);
}
/// The `PresetName` of the first preset in a HandBrake preset export.
fn preset_name(path: &Path) -> Option<String> {
    let json: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    json.get("PresetList")?
        .get(0)?
        .get("PresetName")?
        .as_str()
        .map(str::to_owned)
}
fn eyebrow(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).size(11.0).strong().color(MUTED));
}
fn section(ui: &mut egui::Ui, title: &str, hint: &str) {
    ui.label(RichText::new(title).size(16.0).strong());
    ui.label(RichText::new(hint).size(12.0).color(MUTED));
    ui.add_space(3.0);
}
fn badge(ui: &mut egui::Ui, label: &str, color: Color32) -> egui::Response {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.13))
        .corner_radius(5)
        .inner_margin(egui::Margin::symmetric(8, 5))
        .show(ui, |ui| {
            ui.label(RichText::new(label).color(color).size(12.0).strong());
        })
        .response
}
/// `45% · 120 fps · ETA 1m 23s`, plus the pass when the preset encodes in several.
fn progress_text(p: &VideoProgress) -> String {
    let mut parts = vec![percent(p.fraction())];
    if p.tasks > 1 {
        parts.push(format!("pass {} of {}", p.task, p.tasks));
    }
    if let Some(fps) = p.fps {
        parts.push(format!("{fps:.0} fps"));
    }
    if let Some(eta) = p.eta_seconds {
        parts.push(format!("ETA {}", duration_text(eta)));
    }
    parts.join(" · ")
}
/// Local wall-clock time, e.g. `21:05`.
fn clock_time(time: SystemTime) -> String {
    chrono::DateTime::<chrono::Local>::from(time)
        .format("%H:%M")
        .to_string()
}
fn duration_text(seconds: u64) -> String {
    match (seconds / 3600, seconds / 60 % 60, seconds % 60) {
        (0, 0, s) => format!("{s}s"),
        (0, m, s) => format!("{m}m {s:02}s"),
        (h, m, _) => format!("{h}h {m:02}m"),
    }
}
const FORCE_STOP_TIP: &str =
    "Stop now. The current file is discarded and restarts from the beginning when you resume.";
const SHOW_CURRENT_TIP: &str = "Open the folder of the file running now and select it.";
const EDIT_SETUP_TIP: &str =
    "Change folders or settings. Files converted so far in this queue are discarded.";
const RETRY_FAILED_TIP: &str = "Queue the failed files again. Resume to convert them.";
const RETRY_ARCHIVES_TIP: &str = "Extract the failed archives again, without a password and then with each vault password, and plan the queue anew. Nothing has been converted yet.";
const RETRY_LATE_TIP: &str = "Queue the failed jobs again. Failed archives are extracted first, without a password and then with each vault password; their files join the queue in their own folder. Resume to run them.";
const ADD_PASSWORD_TIP: &str =
    "Add a password to the vault. Use Retry failed afterwards for archives that need it.";
const VAULT_NEW_HINT: &str =
    "Not created yet. Adding a password creates it, starting from an empty list.";
const VAULT_SHARE_HINT: &str =
    r"To share the Python app's vault, choose its config\archive_passwords.json.";
const START_AFTER_EXTRACT_TIP: &str = "After every archive in Input has been extracted and moved, start the batch with the selected conversion settings.";

const PARALLEL_TIP: &str = "How many images (or copies, with Convert off) are converted at the same time. Auto starts as many as the processors allow, takes fewer while other programs are busy or memory runs low, and more again afterwards. Running files are never stopped for this. Videos and archives always run one at a time. 1 converts one file after the other.";

/// The text of the Parallel images choice.
fn parallel_label(parallel: Parallel) -> String {
    match parallel {
        Parallel::Auto => "Auto (adaptive)".into(),
        Parallel::Fixed(1) => "1 (one at a time)".into(),
        Parallel::Fixed(n) => n.to_string(),
    }
}

/// The Parallel images choice: Auto, or a fixed number from 1 to the logical processors (at
/// most `Parallel::MAX_FIXED`). Returns whether it changed.
fn parallel_setting(ui: &mut egui::Ui, parallel: &mut Parallel) -> bool {
    let most = batch_mover::parallel::cores().clamp(1, usize::from(Parallel::MAX_FIXED)) as u8;
    let before = *parallel;
    ui.horizontal(|ui| {
        tip(
            ui.label(RichText::new("Parallel images").size(13.0)),
            PARALLEL_TIP,
        );
        egui::ComboBox::from_id_salt("parallel_images")
            .selected_text(parallel_label(*parallel))
            .show_ui(ui, |ui| {
                ui.selectable_value(parallel, Parallel::Auto, parallel_label(Parallel::Auto));
                for n in 1..=most {
                    let choice = Parallel::Fixed(n);
                    ui.selectable_value(parallel, choice, parallel_label(choice));
                }
            })
            .response
            .on_hover_text(PARALLEL_TIP);
    });
    let hint = match *parallel {
        Parallel::Auto => format!(
            "Up to {} at once, fewer while other programs are busy.",
            batch_mover::parallel::auto_max(batch_mover::parallel::cores())
        ),
        Parallel::Fixed(1) => "One file after the other, as in earlier versions.".into(),
        Parallel::Fixed(n) => format!("Always {n} at once. Videos and archives run alone."),
    };
    ui.label(RichText::new(hint).size(12.0).color(MUTED));
    *parallel != before
}

/// The Parallel images section title: the setting, and while a batch runs the limit in
/// effect now, e.g. `Parallel images · Auto · now 8`.
fn parallel_title(parallel: Parallel, running: Option<usize>) -> String {
    let setting = match parallel {
        Parallel::Auto => "Auto".to_owned(),
        Parallel::Fixed(n) => n.to_string(),
    };
    match (parallel, running) {
        (Parallel::Auto, Some(limit)) => format!("Parallel images · Auto · now {limit}"),
        _ => format!("Parallel images · {setting}"),
    }
}

/// The same tooltip whether or not the widget is enabled.
fn tip(response: egui::Response, text: &str) -> egui::Response {
    response.on_hover_text(text).on_disabled_hover_text(text)
}

/// The main button at the right end of the action bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Primary {
    Scan,
    Start,
    Resume,
    Pause,
    /// Disabled: a pause was requested and the current file is still finishing.
    Pausing,
    /// Disabled: a command is in flight with no batch action to offer yet.
    Wait,
}
impl Primary {
    fn of(state: Option<BatchState>, can_edit: bool) -> Self {
        if can_edit {
            return Self::Scan;
        }
        match state {
            Some(BatchState::Ready) => Self::Start,
            Some(BatchState::Paused) => Self::Resume,
            Some(BatchState::Running | BatchState::Finalizing) => Self::Pause,
            Some(BatchState::Pausing) => Self::Pausing,
            // Finished, Stopped or no batch with a command in flight.
            _ => Self::Wait,
        }
    }
    fn enabled(self) -> bool {
        !matches!(self, Self::Pausing | Self::Wait)
    }
    /// The same width in every state (the button's minimum size), so the bar does not move
    /// when it changes. What Pausing waits for is in the status line (`pausing_text`).
    fn label(self) -> &'static str {
        match self {
            Self::Scan => "Scan input",
            Self::Start => "▶ Start batch",
            Self::Resume => "▶ Resume",
            Self::Pause => "⏸ Pause",
            Self::Pausing => "⏸ Pausing…",
            Self::Wait => "Please wait…",
        }
    }
    fn tooltip(self) -> &'static str {
        match self {
            Self::Scan => "List files in Input without extracting or converting.",
            Self::Start => "Start converting the queue.",
            Self::Resume => "Continue with the next pending file.",
            Self::Pause => "Pause after the files in progress finish. Nothing is lost.",
            Self::Pausing => {
                "Pause lets the files in progress finish first, so nothing is lost; a video can take minutes. Force stop discards them instead, and they restart from the beginning when you resume."
            }
            Self::Wait => "Waiting for the current action to finish.",
        }
    }
}

/// What a click asked the engine for, until the engine answers (`App::shown_state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Requested {
    Pause,
}

/// A file the pause waits for.
struct PausingFile {
    name: String,
    kind: Kind,
    step: Step,
    /// Its encoded, copied or extracted share, when known (not for an image or the restore).
    progress: Option<f32>,
}

/// The action bar's title and hint while pausing: which file the pause waits for and what
/// Force stop would cost, e.g. `Pausing · waiting for clip.mp4 to finish (42%)`, or
/// `Pausing · finishing 8 files` while several run.
fn pausing_text(files: &[PausingFile], combined: Option<f32>) -> (String, String) {
    match files {
        [] => (
            "Pausing".into(),
            "The queue pauses as soon as the engine has stopped starting files.".into(),
        ),
        [file] => {
            let share = file
                .progress
                .map(|p| format!(" ({})", percent(p)))
                .unwrap_or_default();
            match (file.kind, file.step) {
                (Kind::Archive, _) => (
                    format!("Pausing · waiting for {} to finish extracting{share}", file.name),
                    "Force stop discards its partly extracted folder; it is extracted again from the start when you resume.".into(),
                ),
                (_, Step::Metadata) => (
                    format!("Pausing · waiting for {} to finish (restoring its recording date)", file.name),
                    "Force stop keeps the encoded video; only the date restore runs again when you resume.".into(),
                ),
                _ => (
                    format!("Pausing · waiting for {} to finish{share}", file.name),
                    "Force stop discards it; it restarts from the beginning when you resume.".into(),
                ),
            }
        }
        many => {
            let share = combined
                .map(|p| format!(" ({})", percent(p)))
                .unwrap_or_default();
            (
                format!("Pausing · finishing {} files{share}", many.len()),
                "The queue pauses when they are done. Force stop discards them; they restart from the beginning when you resume.".into(),
            )
        }
    }
}

/// Whole percent, the same everywhere a file's progress is shown.
fn percent(fraction: f32) -> String {
    format!("{:.0}%", fraction.clamp(0.0, 1.0) * 100.0)
}

/// The Force stop confirmation for one file: the question and what stopping costs.
fn force_stop_question(name: &str, step: Step, progress: Option<f32>) -> (String, &'static str) {
    match (step, progress) {
        // The date restore of a finished encode runs within one engine tick, so this shows
        // only if a snapshot ever catches it; stopping keeps the encode either way.
        (Step::Metadata, _) => (
            format!("Force stop {name} while its recording date is restored?"),
            "The encoded video is kept. Only the date restore runs again when you resume.",
        ),
        (Step::Convert, Some(p)) => (
            format!("Force stop {name} at {}?", percent(p)),
            "Its progress is discarded and it restarts from the beginning when you resume.",
        ),
        (Step::Convert, None) => (
            format!("Force stop {name}?"),
            "It is discarded and restarts from the beginning when you resume.",
        ),
    }
}

/// The Force stop confirmation for several files: how many, up to three names, and what
/// stopping costs.
fn force_stop_many(names: &[String]) -> (String, String) {
    let shown = names.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
    let more = names.len().saturating_sub(3);
    let listed = if more > 0 {
        format!("{shown} and {more} more")
    } else {
        shown
    };
    (
        format!("Force stop {} files?", names.len()),
        format!(
            "{listed}: their progress is discarded, and they restart from the beginning when you resume."
        ),
    )
}

#[derive(Debug, PartialEq, Eq)]
enum Prompt {
    /// Still waiting for an answer.
    Open,
    /// Keep converting: close without stopping.
    Keep,
    /// Confirmed while the file is still running: send Stop & requeue.
    Stop,
    /// The file finished or the batch stopped first. Nothing is stopped, even when
    /// confirmed in the same frame, because it would hit a file the user did not name.
    Gone,
}
/// `asked` ran when Force stop was clicked, `running` runs now; `choice` is this frame's
/// answer: `Some(true)` for Force stop, `Some(false)` to keep. One file asked about must
/// still run. Several image or copy files end and start all the time, so the window lists
/// the files running now and stops those; it is gone once nothing runs.
fn force_stop_outcome(
    asked: &[uuid::Uuid],
    running: &[uuid::Uuid],
    choice: Option<bool>,
) -> Prompt {
    let current = match asked {
        [one] => running.contains(one),
        _ => !running.is_empty(),
    };
    if !current {
        return Prompt::Gone;
    }
    match choice {
        None => Prompt::Open,
        Some(false) => Prompt::Keep,
        Some(true) => Prompt::Stop,
    }
}

fn primary(label: &str) -> egui::Button<'_> {
    egui::Button::new(
        RichText::new(label)
            .strong()
            .color(Color32::from_rgb(12, 26, 46)),
    )
    .fill(BLUE)
    .corner_radius(7)
    .min_size(Vec2::new(155.0, 42.0))
}
fn metric(ui: &mut egui::Ui, label: &str, value: usize, color: Color32) {
    card()
        .inner_margin(egui::Margin::symmetric(14, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(value.to_string())
                        .size(22.0)
                        .strong()
                        .color(color),
                );
                eyebrow(ui, label);
            });
        });
}
enum PathPicker {
    Folder,
    /// A HandBrake preset; Browse starts in this bundled presets folder unless the field
    /// names an existing file elsewhere.
    Preset(PathBuf),
    Executable,
    /// An existing password vault, such as the legacy app's.
    Vault,
}
/// Open a folder in the platform file manager without waiting for it.
fn open_folder(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    let program = "explorer.exe";
    #[cfg(windows)]
    let path = display_path(path);
    #[cfg(not(windows))]
    let program = "xdg-open";
    std::process::Command::new(program)
        .arg(path)
        .spawn()
        .map(|_| ())
}
/// Returns an error message when the user asked to open a folder and that failed.
fn path_field(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut String,
    kind: PathPicker,
) -> Option<String> {
    path_field_named(ui, label, value, kind, None)
}
/// Path input whose label row shows `name`, or the final path component when `name` is None.
/// Folder fields also get an Open button. Returns an error message if opening failed.
fn path_field_named(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut String,
    kind: PathPicker,
    name: Option<String>,
) -> Option<String> {
    let mut error = None;
    // The text field shows the start of the path, so long paths hide the part that
    // tells folders apart. Echo the final component next to the label instead.
    let name = name.or_else(|| {
        Path::new(value.trim())
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
    });
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), 18.0),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.label(RichText::new(label).size(13.0));
            if let Some(name) = name {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add(
                        egui::Label::new(RichText::new(name).size(12.0).strong().color(BLUE))
                            .truncate(),
                    );
                });
            }
        },
    );
    // Lay out right-to-left so Browse keeps its natural width and the field takes exactly
    // the rest. Fixed widths that overshoot the column make a resizable panel grow every frame.
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), 34.0),
        egui::Layout::right_to_left(egui::Align::Center),
        |ui| {
            if matches!(kind, PathPicker::Folder) {
                let folder = Path::new(value.trim());
                let exists = folder.is_dir();
                let open = ui
                    .add_enabled(
                        exists,
                        egui::Button::new("Open").min_size(Vec2::new(54.0, 34.0)),
                    )
                    .on_hover_text("Show this folder in File Explorer")
                    .on_disabled_hover_text("This folder does not exist yet.");
                if open.clicked()
                    && let Err(e) = open_folder(folder)
                {
                    error = Some(format!("Cannot open {}: {e}", display_path(folder)));
                }
            }
            let browse = ui.add(egui::Button::new("Browse").min_size(Vec2::new(64.0, 34.0)));
            let width = ui.available_width();
            let response = ui.add_sized(
                [width, 34.0],
                egui::TextEdit::singleline(value)
                    .desired_width(width)
                    .vertical_align(egui::Align::Center)
                    .font(egui::FontId::proportional(13.0)),
            );
            if !response.has_focus() && !value.is_empty() {
                response.on_hover_text(value.as_str());
            }
            if browse.clicked() {
                let mut dialog = rfd::FileDialog::new().set_title(label);
                // Existing folders open at themselves; preset/executable files open
                // at their parent. For a new destination, use its closest existing ancestor.
                // A preset that does not exist (or none) opens the bundled presets.
                let field = Path::new(value.trim());
                let directory = match &kind {
                    PathPicker::Preset(bundled) if !field.is_file() && bundled.is_dir() => {
                        Some(bundled.as_path())
                    }
                    _ => field.ancestors().find(|p| p.is_dir()),
                };
                if let Some(directory) = directory {
                    dialog = dialog.set_directory(directory);
                }
                let selected = match kind {
                    PathPicker::Folder => dialog.pick_folder(),
                    PathPicker::Preset(_) => {
                        dialog.add_filter("HandBrake preset", &["json"]).pick_file()
                    }
                    PathPicker::Executable => dialog.add_filter("Executable", &["exe"]).pick_file(),
                    PathPicker::Vault => dialog.add_filter("Password vault", &["json"]).pick_file(),
                };
                if let Some(path) = selected {
                    *value = display_path(&path);
                }
            }
        },
    );
    error
}
fn filename(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}
fn batch_label(state: BatchState, extracting: bool) -> (&'static str, Color32) {
    match state {
        BatchState::Running if extracting => ("Extracting", BLUE),
        BatchState::Ready => ("Ready to start", BLUE),
        BatchState::Running => ("Converting", BLUE),
        BatchState::Finalizing => ("Finalizing output", BLUE),
        BatchState::Pausing => ("Pausing after this file", AMBER),
        BatchState::Paused => ("Paused", AMBER),
        BatchState::Finished => ("Batch finished", GREEN),
        BatchState::Stopped => ("Ready to set up", MUTED),
    }
}
/// A failed archive's class and how many extractions it tried, e.g. `Password required ·
/// 4 attempts: without a password, then 3 vault passwords`.
fn attempts_line(job: &Job) -> Option<String> {
    let label = job.failure?.label();
    Some(match job.attempts {
        0 => label.to_owned(),
        1 => format!("{label} · 1 attempt, without a password"),
        n => format!(
            "{label} · {n} attempts: without a password, then {} vault password{}",
            n - 1,
            if n == 2 { "" } else { "s" }
        ),
    })
}
/// The second line of a queue row: where the file goes, or the folder an archive fills.
fn destination_line(job: &Job) -> String {
    match job.kind {
        Kind::Archive => format!("into folder {}", filename(&job.output)),
        _ => format!("to {}", filename(&job.output)),
    }
}
/// `3 system files skipped (desktop.ini, Thumbs.db)`: the count and the distinct names.
fn skipped_note(skipped: &[PathBuf]) -> Option<String> {
    let mut names: Vec<String> = Vec::new();
    for path in skipped {
        let name = filename(path);
        if !names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
            names.push(name);
        }
    }
    let plural = if skipped.len() == 1 { "" } else { "s" };
    (!skipped.is_empty()).then(|| {
        format!(
            "{} system file{plural} skipped ({})",
            skipped.len(),
            names.join(", ")
        )
    })
}
fn kind_badge(kind: Kind) -> (&'static str, Color32) {
    match kind {
        Kind::Image => ("IMG", BLUE),
        Kind::Video => ("VID", AMBER),
        Kind::Copy => ("COPY", GREEN),
        Kind::Archive => ("ARC", VIOLET),
    }
}
/// The badge of a group row: a source folder, an archive, or the files of the source root.
fn group_badge(kind: GroupKind) -> (&'static str, Color32) {
    match kind {
        GroupKind::Folder => ("DIR", BLUE),
        GroupKind::Archive => ("ARC", VIOLET),
        GroupKind::Root => ("ROOT", MUTED),
    }
}
/// The status chip of a group; `extracting` is the running archive's extracted share.
fn status_chip(status: Status, extracting: Option<f32>) -> (String, Color32) {
    match status {
        Status::Pending => ("Pending".into(), MUTED),
        Status::Extracting => match extracting {
            Some(p) => (format!("Extracting {}", percent(p)), BLUE),
            None => ("Extracting".into(), BLUE),
        },
        Status::Extracted => ("Extracted".into(), GREEN),
        Status::ArchiveFailed(failure) => (failure.label().into(), RED),
        Status::Converting => ("Converting".into(), BLUE),
        Status::Copying => ("Copying".into(), BLUE),
        Status::Paused => ("Paused".into(), AMBER),
        Status::Converted { copied: true } => ("Copied".into(), BLUE),
        Status::Converted { copied: false } => ("Converted".into(), BLUE),
        Status::Done => ("Done".into(), GREEN),
        Status::NeedsAttention => ("Needs attention".into(), AMBER),
    }
}
/// The live share of the job at `index`, while it runs its conversion, copy or extraction.
fn live_fraction(
    batch: &Session,
    live: &HashMap<uuid::Uuid, VideoProgress>,
    index: usize,
) -> Option<f32> {
    let job = &batch.jobs[index];
    (job.state == JobState::Running && job.step == Step::Convert)
        .then(|| live.get(&job.id).map(|p| p.fraction()))
        .flatten()
}
/// The bar, count and status of a group row under `filter`.
fn group_progress(
    batch: &Session,
    group: &Group,
    filter: Filter,
    live: &HashMap<uuid::Uuid, VideoProgress>,
) -> (f32, String, Status, Option<f32>) {
    let counts = group.counts(filter);
    let status = group.status(batch, filter);
    let extracting = group.archive.and_then(|i| live_fraction(batch, live, i));
    let fraction = match status {
        Status::Extracting => extracting.unwrap_or(0.0),
        _ if counts.total == 0 => 0.0,
        _ => {
            // The shares of its files in flight; most groups have none or a few.
            let partial: f32 = if counts.in_flight == 0 {
                0.0
            } else {
                group
                    .filtered(batch, filter)
                    .filter_map(|i| live_fraction(batch, live, i))
                    .sum()
            };
            let failed = counts.failed.min(counts.total);
            ((counts.done() + failed) as f32 + partial) / counts.total as f32
        }
    };
    let count = match filter {
        Filter::Failed => format!("{} failed", counts.failed),
        _ if counts.total == 0 => String::new(),
        _ => format!("{}/{}", counts.done(), counts.total),
    };
    (fraction.clamp(0.0, 1.0), count, status, extracting)
}
/// A thin 110 px progress bar that stays empty at 0% (egui's bar draws a dot there).
fn bar(ui: &mut egui::Ui, fraction: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(110.0, 6.0), egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 3, BG);
    let fraction = fraction.clamp(0.0, 1.0);
    if fraction > 0.0 {
        let mut fill = rect;
        fill.set_width((rect.width() * fraction).max(rect.height()));
        painter.rect_filled(fill, 3, color);
    }
}
/// What the overview list draws from.
struct Shown<'a> {
    batch: &'a Session,
    overview: &'a Overview,
    activity: &'a Activity,
    filter: Filter,
    live: &'a HashMap<uuid::Uuid, VideoProgress>,
    /// The active row's spinner turns.
    spinning: bool,
}
/// Room for a spinner, also where none turns, so the chips beside it never move.
const SPINNER: f32 = 14.0;
/// A spinner in a fixed square. It animates only while `on` and visible, and then asks for
/// about 30 frames a second; egui's own `Spinner` asks for one at the display rate.
fn spinner(ui: &mut egui::Ui, on: bool) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(SPINNER), egui::Sense::hover());
    if !on || !ui.is_rect_visible(rect) {
        return;
    }
    // egui subtracts the predicted frame time (about 17 ms) from the delay.
    ui.ctx().request_repaint_after(Duration::from_millis(50));
    let turn = ui.input(|i| i.time) * std::f64::consts::TAU;
    let radius = SPINNER / 2.0 - 1.5;
    let points: Vec<egui::Pos2> = (0..=24)
        .map(|i| {
            // A three-quarter arc going round.
            let angle = turn + i as f64 / 24.0 * 1.5 * std::f64::consts::PI;
            let (sin, cos) = angle.sin_cos();
            rect.center() + radius * Vec2::new(cos as f32, sin as f32)
        })
        .collect();
    ui.painter()
        .add(egui::Shape::line(points, egui::Stroke::new(2.0_f32, BLUE)));
}
/// The overview list: one row per group that `filter` shows. Returns the group clicked.
fn group_list(ui: &mut egui::Ui, shown: &Shown, height: f32) -> Option<groups::Key> {
    let Shown {
        batch,
        overview,
        activity,
        filter,
        live,
        spinning,
    } = *shown;
    let rows: Vec<usize> = (0..overview.groups.len())
        .filter(|&i| overview.groups[i].visible(filter))
        .collect();
    if rows.is_empty() {
        ui.add_space(30.0);
        let text = if batch.extracting {
            "No archives in this view."
        } else {
            "No folders in this view."
        };
        ui.label(RichText::new(text).color(MUTED));
        ui.add_space(30.0);
        return None;
    }
    let mut clicked = None;
    egui::ScrollArea::vertical()
        .id_salt("group_list")
        .scroll_source(MOUSE_SCROLL)
        .max_height(height)
        .show_rows(ui, 64.0, rows.len(), |ui, range| {
            for row in range {
                let group = &overview.groups[rows[row]];
                // Every group with a file in flight; held between two files, so the
                // highlight does not blink (`groups::Activity`).
                let active = activity.is_active(rows[row]);
                let (fraction, count, _, extracting) = group_progress(batch, group, filter, live);
                let status = activity.status(rows[row], group, batch, filter);
                let (label, color) = status_chip(status, extracting);
                let counts_anything =
                    group.counts(filter).total > 0 || status == Status::Extracting;
                let detail = match group.archive.map(|i| &batch.jobs[i]) {
                    Some(archive) => format!("{} {}", filename(&archive.input), group.preview),
                    None => group.preview.clone(),
                };
                let response = egui::Frame::new()
                    .fill(if active {
                        Color32::from_rgb(30, 48, 72)
                    } else if row % 2 == 0 {
                        PANEL
                    } else {
                        CARD
                    })
                    .stroke(if active {
                        egui::Stroke::new(1.0_f32, BLUE.gamma_multiply(0.7))
                    } else {
                        egui::Stroke::NONE
                    })
                    .corner_radius(6)
                    .inner_margin(10)
                    .show(ui, |ui| {
                        ui.set_width((ui.available_width() - 2.0).max(0.0));
                        ui.horizontal(|ui| {
                            let (kind, kind_color) = group_badge(group.kind);
                            badge(ui, kind, kind_color);
                            // Fixed columns, so bars, counts and chips line up across rows.
                            let name_width = (ui.available_width() - 492.0).max(120.0);
                            ui.allocate_ui_with_layout(
                                Vec2::new(name_width, 40.0),
                                egui::Layout::top_down(egui::Align::Min),
                                |ui| {
                                    ui.set_min_width(name_width);
                                    ui.add(
                                        egui::Label::new(RichText::new(&group.name).strong())
                                            .truncate(),
                                    );
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&detail).size(12.0).color(MUTED),
                                        )
                                        .truncate(),
                                    );
                                },
                            );
                            // No bar while there is nothing to count yet (or the archive failed).
                            if counts_anything {
                                bar(ui, fraction, color);
                            } else {
                                ui.add_space(110.0);
                            }
                            ui.allocate_ui_with_layout(
                                Vec2::new(76.0, 20.0),
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.label(RichText::new(&count).size(13.0).strong());
                                },
                            );
                            ui.allocate_ui_with_layout(
                                Vec2::new(172.0, 30.0),
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    ui.set_min_width(172.0);
                                    spinner(ui, spinning && active);
                                    badge(ui, &label, color);
                                },
                            );
                            let failed = group.counts(filter).failed;
                            if failed > 0
                                && filter != Filter::Failed
                                && !matches!(status, Status::ArchiveFailed(_))
                            {
                                badge(ui, &format!("{failed} failed"), AMBER);
                            }
                        });
                    })
                    .response
                    .interact(egui::Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                if response.clicked() {
                    clicked = Some(group.key.clone());
                }
            }
        });
    clicked
}
fn job_label(job: &Job) -> (&'static str, Color32) {
    let copy = job.kind == Kind::Copy;
    if job.kind == Kind::Archive {
        return match &job.state {
            JobState::Pending => ("Pending", MUTED),
            JobState::Running => ("Extracting", BLUE),
            JobState::Staged | JobState::Completed => ("Extracted", GREEN),
            JobState::Failed(_) => (job.failure.unwrap_or(ArchiveFailure::Other).label(), RED),
        };
    }
    match (&job.state, job.step) {
        (JobState::Pending, Step::Metadata) => ("Encoded", BLUE),
        (JobState::Running, Step::Metadata) => ("Restoring date", BLUE),
        (JobState::Pending, _) => ("Pending", MUTED),
        (JobState::Running, _) if copy => ("Copying", BLUE),
        (JobState::Running, _) => ("Converting", BLUE),
        (JobState::Staged, _) if copy => ("Copied", BLUE),
        (JobState::Staged, _) => ("Converted", BLUE),
        (JobState::Completed, _) => ("Completed", GREEN),
        (JobState::Failed(_), _) => ("Failed", RED),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_bundled_logo_images_decode() {
        let icon = icon();
        assert_eq!((icon.width, icon.height), (256, 256));
        assert_eq!(icon.rgba.len(), 256 * 256 * 4);
        let mark = decode_png(HEADER_MARK_PNG).expect("header mark decodes");
        assert_eq!(mark.dimensions(), (96, 96));
    }

    #[test]
    fn a_restored_queue_with_the_former_default_vault_uses_its_copy() {
        let temp = tempfile::tempdir().unwrap();
        let legacy = temp.path().join("app").join("config").join(vault::FILE);
        let default = temp.path().join("data").join(vault::FILE);
        // Not copied (yet): the recorded vault stays.
        assert_eq!(restored_vault(&legacy, &legacy, &default), None);
        std::fs::create_dir_all(default.parent().unwrap()).unwrap();
        std::fs::write(&default, b"{}").unwrap();
        assert_eq!(
            restored_vault(&legacy, &legacy, &default),
            Some(default.clone())
        );
        // Also as the checkpoint may record it, with the extended-length prefix.
        let prefixed = PathBuf::from(format!(r"\\?\{}", legacy.display()));
        assert_eq!(
            restored_vault(&prefixed, &legacy, &default),
            Some(default.clone())
        );
        // Any other vault, such as the Python app's, is kept.
        let other = temp.path().join("python").join(vault::FILE);
        assert_eq!(restored_vault(&other, &legacy, &default), None);
        // A failed copy leaves the former default as the default: nothing to map.
        assert_eq!(restored_vault(&legacy, &legacy, &legacy), None);
    }
    use batch_mover::groups::media;

    #[test]
    fn copies_show_a_copy_badge_and_filter_by_media_type() {
        let job = |name: &str, kind| Job {
            id: uuid::Uuid::new_v4(),
            input: PathBuf::from("C:/in").join(name),
            output: PathBuf::from("C:/out").join(name),
            staging: PathBuf::from("C:/temp/x"),
            kind,
            state: JobState::Running,
            source_size: 1,
            source_modified: 1,
            step: Step::Convert,
            creation_time: None,
            creation_tag: None,
            archive: None,
            failure: None,
            volumes: Vec::new(),
            attempts: 0,
        };
        assert_eq!(kind_badge(Kind::Copy).0, "COPY");
        let skipped = ["a/desktop.ini", "b/Thumbs.db", "c/Desktop.ini"].map(PathBuf::from);
        assert_eq!(
            skipped_note(&skipped).unwrap(),
            "3 system files skipped (desktop.ini, Thumbs.db)"
        );
        assert_eq!(skipped_note(&[]), None);
        assert_eq!(media(&job("a.PNG", Kind::Copy)), Some(Kind::Image));
        assert_eq!(media(&job("b.mkv", Kind::Copy)), Some(Kind::Video));
        assert_eq!(media(&job("notes.txt", Kind::Copy)), None); // All files only.
        assert_eq!(media(&job("c.png", Kind::Image)), Some(Kind::Image));
        assert_eq!(job_label(&job("a.png", Kind::Copy)).0, "Copying");
        assert_eq!(job_label(&job("a.png", Kind::Image)).0, "Converting");
        let mut staged = job("a.txt", Kind::Copy);
        staged.state = JobState::Staged;
        assert_eq!(job_label(&staged).0, "Copied");
    }

    #[test]
    fn archives_show_their_own_badge_labels_and_stay_out_of_the_media_tabs() {
        let mut archive = Job {
            id: uuid::Uuid::new_v4(),
            input: "C:/in/女巫.zip".into(),
            output: "C:/out/女巫".into(),
            staging: "C:/temp/extracted/x".into(),
            kind: Kind::Archive,
            state: JobState::Running,
            source_size: 1,
            source_modified: 1,
            step: Step::Convert,
            creation_time: None,
            creation_tag: None,
            archive: None,
            failure: None,
            volumes: Vec::new(),
            attempts: 0,
        };
        assert_eq!(kind_badge(Kind::Archive).0, "ARC");
        assert_eq!(job_label(&archive).0, "Extracting");
        assert_eq!(destination_line(&archive), "into folder 女巫");
        assert_eq!(media(&archive), None);
        archive.state = JobState::Completed;
        assert_eq!(job_label(&archive).0, "Extracted");
        archive.state = JobState::Failed("encrypted".into());
        archive.failure = Some(ArchiveFailure::PasswordRequired);
        assert_eq!(job_label(&archive), ("Password required", RED));
        archive.failure = Some(ArchiveFailure::Corrupt);
        assert_eq!(job_label(&archive).0, "Corrupt or unsupported");
        archive.failure = Some(ArchiveFailure::PasswordRequired);
        archive.attempts = 4;
        assert_eq!(
            attempts_line(&archive).unwrap(),
            "Password required · 4 attempts: without a password, then 3 vault passwords"
        );
        archive.attempts = 2;
        assert!(
            attempts_line(&archive)
                .unwrap()
                .ends_with("then 1 vault password")
        );
        archive.attempts = 1;
        assert!(
            attempts_line(&archive)
                .unwrap()
                .ends_with("1 attempt, without a password")
        );
        assert_eq!(
            (passwords(1), passwords(3)),
            ("1 password".into(), "3 passwords".into())
        );
        archive.failure = None;
        assert_eq!(attempts_line(&archive), None);
        assert_eq!(job_label(&archive).0, "Failed");
        assert_eq!(batch_label(BatchState::Running, true).0, "Extracting");
        assert_eq!(batch_label(BatchState::Running, false).0, "Converting");
    }

    #[test]
    fn group_rows_show_progress_counts_and_status() {
        let job = |output: &str, kind, state| Job {
            id: uuid::Uuid::new_v4(),
            input: PathBuf::from("C:/in").join(output),
            output: PathBuf::from("C:/out").join(output),
            staging: PathBuf::from("C:/temp/x"),
            kind,
            state,
            source_size: 1,
            source_modified: 1,
            step: Step::Convert,
            creation_time: None,
            creation_tag: None,
            archive: None,
            failure: None,
            volumes: Vec::new(),
            attempts: 0,
        };
        let mut archive = job("photos", Kind::Archive, JobState::Running);
        archive.input = "C:/in/photos.zip".into();
        let mut s = session_of(vec![
            archive,
            job("A/1.jpg", Kind::Image, JobState::Completed),
            job("A/2.jpg", Kind::Image, JobState::Failed("bad".into())),
            job("A/3.mp4", Kind::Video, JobState::Running),
            job("A/4.jpg", Kind::Image, JobState::Pending),
        ]);
        let half = VideoProgress {
            task: 1,
            tasks: 1,
            percent: 50.0,
            fps: None,
            avg_fps: None,
            eta_seconds: None,
        };
        let o = Overview::new(&s);
        let (a, photos) = (&o.groups[0], &o.groups[1]);
        assert_eq!(group_badge(a.kind).0, "DIR");
        assert_eq!(group_badge(photos.kind).0, "ARC");
        // Done, failed and half of the running video out of four files.
        let live = HashMap::from([(s.jobs[3].id, half)]);
        let (fraction, count, status, _) = group_progress(&s, a, Filter::All, &live);
        assert!((fraction - 2.5 / 4.0).abs() < 1e-6, "{fraction}");
        assert_eq!((count.as_str(), status), ("1/4", Status::Converting));
        let (_, count, _, _) = group_progress(&s, a, Filter::Failed, &live);
        assert_eq!(count, "1 failed");
        let (_, count, _, _) = group_progress(&s, a, Filter::Videos, &live);
        assert_eq!(count, "0/1");
        // The archive being extracted shows the extracted share.
        let live = HashMap::from([(s.jobs[0].id, half)]);
        let (fraction, count, status, extracting) = group_progress(&s, photos, Filter::All, &live);
        assert_eq!((fraction, count.as_str()), (0.5, ""));
        assert_eq!(
            status_chip(status, extracting),
            ("Extracting 50%".to_owned(), BLUE)
        );
        s.jobs[0].state = JobState::Failed("encrypted".into());
        s.jobs[0].failure = Some(ArchiveFailure::PasswordRequired);
        let o = Overview::new(&s);
        let (_, _, status, _) = group_progress(&s, &o.groups[1], Filter::All, &HashMap::new());
        assert_eq!(
            status_chip(status, None),
            ("Password required".to_owned(), RED)
        );
        for (status, label) in [
            (Status::Pending, "Pending"),
            (Status::Paused, "Paused"),
            (Status::Copying, "Copying"),
            (Status::Converted { copied: true }, "Copied"),
            (Status::Done, "Done"),
            (Status::Extracted, "Extracted"),
            (Status::NeedsAttention, "Needs attention"),
        ] {
            assert_eq!(status_chip(status, None).0, label);
        }
    }
    fn session_of(jobs: Vec<Job>) -> Session {
        Session {
            version: 2,
            id: uuid::Uuid::new_v4(),
            config: Config {
                input: "C:/in".into(),
                output: "C:/out".into(),
                handbrake: "".into(),
                sevenzip: "".into(),
                vault: "".into(),
                preset: "".into(),
                convert: true,
                quality: 85,
                resolution: [2000, 2000],
                auto_extract: true,
                reorganize: false,
                rename: false,
                keep_modified_time: false,
                sound: SoundSettings::default(),
                shutdown: ShutdownSettings::default(),
                parallel: Parallel::default(),
            },
            state: BatchState::Running,
            jobs,
            completion_notified: false,
            folders: Vec::new(),
            skipped: Vec::new(),
            extracting: false,
            archive_setup: None,
        }
    }

    #[test]
    fn primary_button_per_state() {
        let cases = [
            (None, true, Primary::Scan, "Scan input", true),
            (
                Some(BatchState::Finished),
                true,
                Primary::Scan,
                "Scan input",
                true,
            ),
            (
                Some(BatchState::Ready),
                false,
                Primary::Start,
                "▶ Start batch",
                true,
            ),
            (
                Some(BatchState::Paused),
                false,
                Primary::Resume,
                "▶ Resume",
                true,
            ),
            (
                Some(BatchState::Running),
                false,
                Primary::Pause,
                "⏸ Pause",
                true,
            ),
            (
                Some(BatchState::Finalizing),
                false,
                Primary::Pause,
                "⏸ Pause",
                true,
            ),
            (
                Some(BatchState::Pausing),
                false,
                Primary::Pausing,
                "⏸ Pausing…",
                false,
            ),
            // can_edit is false for these only while a command is in flight.
            (
                Some(BatchState::Finished),
                false,
                Primary::Wait,
                "Please wait…",
                false,
            ),
            (None, false, Primary::Wait, "Please wait…", false),
        ];
        for (state, can_edit, action, label, enabled) in cases {
            assert_eq!(Primary::of(state, can_edit), action, "{state:?}");
            assert_eq!(action.label(), label);
            assert_eq!(action.enabled(), enabled);
            assert!(!action.tooltip().is_empty());
        }
    }

    #[test]
    fn pausing_names_what_it_waits_for_in_the_status_line() {
        let file = |name: &str, kind, step, progress| PausingFile {
            name: name.into(),
            kind,
            step,
            progress,
        };
        // A video: its name and progress, rounded like the queue's "Converting 42%" badge.
        let (title, hint) = pausing_text(
            &[file(
                "ORGE_女巫 (4).mp4",
                Kind::Video,
                Step::Convert,
                Some(0.416),
            )],
            Some(0.416),
        );
        assert_eq!(
            title,
            "Pausing · waiting for ORGE_女巫 (4).mp4 to finish (42%)"
        );
        assert!(hint.starts_with("Force stop discards it") && hint.contains("beginning"));
        // An image has no progress; the date restore keeps the encode.
        let (title, _) = pausing_text(&[file("a.jpg", Kind::Image, Step::Convert, None)], None);
        assert_eq!(title, "Pausing · waiting for a.jpg to finish");
        let (title, hint) = pausing_text(&[file("v.mp4", Kind::Video, Step::Metadata, None)], None);
        assert!(title.contains("restoring its recording date"));
        assert!(hint.contains("keeps the encoded video"));
        let (title, _) = pausing_text(
            &[file("x.7z", Kind::Archive, Step::Convert, Some(0.5))],
            None,
        );
        assert_eq!(
            title,
            "Pausing · waiting for x.7z to finish extracting (50%)"
        );
        // Several: how many, with their combined share when known.
        let images: Vec<_> = (0..8)
            .map(|i| file(&format!("{i}.jpg"), Kind::Image, Step::Convert, None))
            .collect();
        assert_eq!(pausing_text(&images, None).0, "Pausing · finishing 8 files");
        assert_eq!(
            pausing_text(&images[..3], Some(0.5)).0,
            "Pausing · finishing 3 files (50%)"
        );
        assert_eq!(pausing_text(&[], None).0, "Pausing");
        // The button keeps one label, so the bar does not move.
        assert_eq!(Primary::Pausing.label(), "⏸ Pausing…");
    }

    #[test]
    fn the_parallel_title_shows_the_limit_in_effect_while_running() {
        assert_eq!(
            parallel_title(Parallel::Auto, Some(8)),
            "Parallel images · Auto · now 8"
        );
        assert_eq!(
            parallel_title(Parallel::Auto, None),
            "Parallel images · Auto"
        );
        assert_eq!(
            parallel_title(Parallel::Fixed(4), Some(4)),
            "Parallel images · 4"
        );
    }

    #[test]
    fn copies_in_flight_add_their_shares_to_the_group_row() {
        let job = |output: &str, state| Job {
            id: uuid::Uuid::new_v4(),
            input: PathBuf::from("C:/in").join(output),
            output: PathBuf::from("C:/out").join(output),
            staging: PathBuf::from("C:/temp/x"),
            kind: Kind::Copy,
            state,
            source_size: 1,
            source_modified: 1,
            step: Step::Convert,
            creation_time: None,
            creation_tag: None,
            archive: None,
            failure: None,
            volumes: Vec::new(),
            attempts: 0,
        };
        let s = session_of(vec![
            job("A/1.bin", JobState::Running),
            job("A/2.bin", JobState::Running),
            job("A/3.bin", JobState::Pending),
            job("A/4.bin", JobState::Completed),
        ]);
        let share = |percent| VideoProgress {
            task: 1,
            tasks: 1,
            percent,
            fps: None,
            avg_fps: None,
            eta_seconds: None,
        };
        let live = HashMap::from([(s.jobs[0].id, share(50.0)), (s.jobs[1].id, share(25.0))]);
        let o = Overview::new(&s);
        let (fraction, count, status, _) = group_progress(&s, &o.groups[0], Filter::All, &live);
        assert!((fraction - 1.75 / 4.0).abs() < 1e-6, "{fraction}");
        assert_eq!((count.as_str(), status), ("1/4", Status::Copying));
    }

    #[test]
    fn force_stop_question_names_the_file_and_what_is_lost() {
        let (question, detail) =
            force_stop_question("ORGE_女巫 (4).mp4", Step::Convert, Some(0.42));
        assert_eq!(question, "Force stop ORGE_女巫 (4).mp4 at 42%?");
        assert!(detail.contains("restarts from the beginning"));
        let (question, _) = force_stop_question("photo.jpg", Step::Convert, None);
        assert_eq!(question, "Force stop photo.jpg?");
        // Several files: how many, and up to three names.
        let names: Vec<String> = (1..=5).map(|n| format!("photo {n}.jpg")).collect();
        let (question, detail) = force_stop_many(&names);
        assert_eq!(question, "Force stop 5 files?");
        assert!(
            detail.starts_with("photo 1.jpg, photo 2.jpg, photo 3.jpg and 2 more: "),
            "{detail}"
        );
        assert!(detail.contains("restart from the beginning"));
        let (_, detail) = force_stop_many(&names[..2]);
        assert!(detail.starts_with("photo 1.jpg, photo 2.jpg: "), "{detail}");
        // A stopped date restore keeps the encode, so the text must not claim a full restart.
        let (_, detail) = force_stop_question("clip.mp4", Step::Metadata, Some(1.0));
        assert!(detail.contains("encoded video is kept"));
        assert!(!detail.contains("beginning"));
    }

    #[test]
    fn force_stop_is_sent_only_after_confirming_while_the_named_file_still_runs() {
        let asked = uuid::Uuid::new_v4();
        let other = uuid::Uuid::new_v4();
        let one = [asked];
        assert_eq!(force_stop_outcome(&one, &[asked], None), Prompt::Open);
        assert_eq!(
            force_stop_outcome(&one, &[asked], Some(false)),
            Prompt::Keep
        );
        assert_eq!(force_stop_outcome(&one, &[asked], Some(true)), Prompt::Stop);
        // The file finished (paused, or the next file started) before the answer.
        assert_eq!(force_stop_outcome(&one, &[], Some(true)), Prompt::Gone);
        assert_eq!(force_stop_outcome(&one, &[other], Some(true)), Prompt::Gone);
        assert_eq!(force_stop_outcome(&one, &[other], None), Prompt::Gone);
        // Several images: files end and start meanwhile; the window lists and stops the
        // files running at the answer, and is gone only once none runs.
        let several = [asked, other];
        let third = uuid::Uuid::new_v4();
        assert_eq!(
            force_stop_outcome(&several, &[other, third], Some(true)),
            Prompt::Stop
        );
        assert_eq!(force_stop_outcome(&several, &[third], None), Prompt::Open);
        assert_eq!(force_stop_outcome(&several, &[], Some(true)), Prompt::Gone);
    }
}
