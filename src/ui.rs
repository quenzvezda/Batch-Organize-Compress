mod i18n;
mod inventory_tree;
mod settings_modal;
mod setup;

use batch_mover::{
    archive,
    engine::{Command, Engine, Event},
    groups::{self, Activity, Filter, Group, GroupKind, Navigation, Overview, Status},
    input::{self, EntryKind},
    model::*,
    paths::display as display_path,
    power::PendingShutdown,
    runtime::{self, Locations},
    session,
    settings::{self, Remembered, Sections, UiPrefs},
    tools, vault,
};
use eframe::egui::{self, Color32, RichText, Vec2};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::{Duration, Instant, SystemTime},
};

const BG: Color32 = Color32::from_rgb(14, 19, 28);
const PANEL: Color32 = Color32::from_rgb(19, 26, 38);
const CARD: Color32 = Color32::from_rgb(24, 33, 47);
const INPUT_BG: Color32 = Color32::from_rgb(16, 22, 33);
const LINE: Color32 = Color32::from_rgb(39, 52, 71);
const TEXT: Color32 = Color32::from_rgb(229, 237, 248);
const MUTED: Color32 = Color32::from_rgb(136, 155, 181);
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
    style.visuals.extreme_bg_color = INPUT_BG;
    style.visuals.faint_bg_color = CARD;
    style.visuals.override_text_color = Some(TEXT);
    style.visuals.selection.bg_fill = Color32::from_rgb(34, 52, 79);
    style.visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0_f32, LINE);
    style.visuals.widgets.inactive.bg_fill = Color32::from_rgb(30, 42, 60);
    style.visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(30, 42, 60);
    style.visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, LINE);
    style.visuals.widgets.inactive.corner_radius = egui::CornerRadius::same(6);
    style.visuals.widgets.hovered.bg_fill = Color32::from_rgb(40, 57, 81);
    style.visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(40, 57, 81);
    style.visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0_f32, BLUE.gamma_multiply(0.75));
    style.visuals.widgets.hovered.corner_radius = egui::CornerRadius::same(6);
    style.visuals.widgets.active.bg_fill = Color32::from_rgb(48, 76, 114);
    style.visuals.widgets.active.weak_bg_fill = Color32::from_rgb(48, 76, 114);
    style.visuals.widgets.active.corner_radius = egui::CornerRadius::same(6);
    style.spacing.item_spacing = Vec2::new(8.0, 7.0);
    style.spacing.button_padding = Vec2::new(11.0, 6.0);
    style.spacing.interact_size = Vec2::new(36.0, 28.0);
    style
        .text_styles
        .insert(egui::TextStyle::Body, egui::FontId::proportional(13.5));
    style
        .text_styles
        .insert(egui::TextStyle::Button, egui::FontId::proportional(13.0));
    style
        .text_styles
        .insert(egui::TextStyle::Small, egui::FontId::proportional(11.5));
    style
        .text_styles
        .insert(egui::TextStyle::Heading, egui::FontId::proportional(20.0));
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

/// A button of the inventory's archive banner.
#[derive(Clone, Copy)]
enum BannerClick {
    Extract,
    ListAll,
    StopListing,
}

/// Which list **Move to Archived originals** was clicked for: the Input inventory (the
/// engine scans Input again) or the files the open queue left out (`Session::skipped`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OthersFrom {
    Inventory,
    Queue,
}

/// The move to Archived originals in progress, from the engine's `Event::MoveProgress`.
#[derive(Debug, Clone, PartialEq)]
struct MoveCard {
    done: usize,
    total: usize,
    bytes_done: u64,
    bytes_total: u64,
    /// The file being moved, relative to Input (a dropped one by its full path).
    current: PathBuf,
    /// Dropped items move into Input (`Command::MoveIntoInput`), not to Archived originals.
    into_input: bool,
    /// Stop was clicked; the file in progress still finishes.
    stopping: bool,
}

/// An item dropped on the window, read once when it lands: what it is and, for a file, its
/// size. The chooser only shows them; the engine inspects the items again before a move.
#[derive(Debug, Clone)]
struct DroppedItem {
    path: PathBuf,
    kind: EntryKind,
    /// `None` for a folder (counted by the inspection) or a file that cannot be read.
    bytes: Option<u64>,
}
impl DroppedItem {
    fn new(path: PathBuf) -> Self {
        let metadata = std::fs::metadata(&path).ok();
        let folder = metadata.as_ref().is_some_and(std::fs::Metadata::is_dir);
        Self {
            kind: if folder {
                EntryKind::Folder
            } else {
                EntryKind::of_file_name(&path)
            },
            bytes: metadata.filter(|m| !m.is_dir()).map(|m| m.len()),
            path,
        }
    }
}

/// The button clicked in the chooser for dropped items (`drop_prompt`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DropChoice {
    Cancel,
    Input,
    Output,
    Move,
}

/// *Move into Input* was chosen for dropped items: waiting for the engine's count
/// (`Event::DropInspected`), then for the user's confirmation.
#[derive(Debug, Clone)]
struct DropMove {
    items: Vec<PathBuf>,
    /// The Input field when the drop was inspected; the move goes there.
    input: PathBuf,
    inspected: Option<DropInspected>,
}

/// `Event::DropInspected`, kept for the confirmation.
#[derive(Debug, Clone)]
struct DropInspected {
    request_id: uuid::Uuid,
    files: usize,
    bytes: u64,
    folders: usize,
    cross_volume: bool,
    collisions: Vec<PathBuf>,
    rejected: Vec<(PathBuf, String)>,
}
impl MoveCard {
    /// The moved share for the progress bar: by bytes once their total is known, else by
    /// files.
    fn fraction(&self) -> f32 {
        if self.bytes_total > 0 {
            (self.bytes_done as f64 / self.bytes_total as f64).min(1.0) as f32
        } else if self.total > 0 {
            self.done as f32 / self.total as f32
        } else {
            0.0
        }
    }
    fn title(&self, s: &i18n::Strings) -> &'static str {
        if self.into_input {
            s.move_into_input_title
        } else {
            s.move_title
        }
    }
}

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
    /// The last scan of Input and the Input field it was made for. Shared, so a frame that
    /// draws it does not copy its lists.
    inventory: Option<(String, Arc<input::Inventory>)>,
    /// That scan as a folder tree with its open folders, built when the scan arrives.
    inventory_tree: inventory_tree::Tree,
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
    /// Persisted UI preferences (language, dynamic titlebar, force-stop prompt, etc.).
    ui_prefs: UiPrefs,
    /// JetBrains-style two-pane Settings dialog.
    settings_modal: settings_modal::SettingsModal,
    /// Whether the Archived originals sub-row in the Folders card is expanded.
    show_archived_path: bool,
    /// Folder search filter in the workspace toolbar.
    folder_search: String,
    /// Last OS window title sent via `ViewportCommand::Title`.
    last_window_title: String,
    /// Start timestamp and initial progress fraction of the active run, for ETA calculation.
    run_started: Option<(Instant, f32)>,
    /// Previous batch state, to detect completion for `open_output_on_finish`.
    prev_batch_state: Option<BatchState>,
    /// Whether this thread currently holds off Windows sleep (`power::keep_awake`).
    awake: bool,
    /// The "move the other files to Archived originals" confirmation is open, for this list.
    others_prompt: Option<OthersFrom>,
    /// Files are being moved to Archived originals (`Command::ArchiveOthers`), until
    /// `Event::MoveFinished`. Scanning, starting and editing the setup wait for it.
    moving: Option<MoveCard>,
    /// Files or folders dropped on the window, waiting for the chooser (`drop_prompt`): *Use
    /// this folder as* Input or Output for one folder, *Move into Input* for anything.
    dropped: Option<Vec<DroppedItem>>,
    /// *Move into Input* waiting for the engine's count and the confirmation (`drop_confirm`).
    drop_move: Option<DropMove>,
    /// Bundled presets discovered in `locations.presets` as `(PresetName, path)`.
    bundled_presets: Vec<(String, PathBuf)>,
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
            inventory_tree: inventory_tree::Tree::default(),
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
            ui_prefs: loaded.settings.ui,
            settings_modal: settings_modal::SettingsModal::default(),
            show_archived_path: false,
            folder_search: String::new(),
            last_window_title: "Batch Mover".to_owned(),
            run_started: None,
            prev_batch_state: None,
            awake: false,
            others_prompt: None,
            moving: None,
            dropped: None,
            drop_move: None,
            bundled_presets: discover_presets(&locations.presets),
        };
        // What the sidebar starts with is not a change. A stored override that no longer
        // exists shows the default but stays stored (the drive may come back) until the user
        // changes that field or scans with the default.
        let seen = app.setup();
        app.remembered.resync(seen);
        app.check_tools();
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
        self.remembered.set_ui(self.ui_prefs, now);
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
    /// Hold off Windows sleep while the batch works and the setting is on; release it as
    /// soon as either stops. Only a change calls Windows, so this is cheap per frame.
    fn sync_keep_awake(&mut self) {
        let want = self.ui_prefs.keep_awake
            && self
                .batch
                .as_ref()
                .is_some_and(|batch| batch_mover::power::needs_awake(batch.state));
        if want == self.awake {
            return;
        }
        self.awake = want;
        let (level, error) = match batch_mover::power::keep_awake(want) {
            Ok(()) => ("INFO", None),
            Err(error) => ("WARN", Some(format!("{error:#}"))),
        };
        let _ = self.engine.commands.send(Command::Log {
            level,
            event: "keep_awake",
            data: serde_json::json!({ "on": want, "error": error }),
        });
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
    /// A command is unanswered or files are being moved: the buttons that send work wait.
    fn busy(&self) -> bool {
        self.pending || self.moving.is_some()
    }
    /// No queue is open: there is none, or it finished or was stopped.
    fn queue_closed(&self) -> bool {
        self.batch
            .as_ref()
            .is_none_or(|s| matches!(s.state, BatchState::Finished | BatchState::Stopped))
    }
    fn can_edit(&self) -> bool {
        !self.busy() && self.queue_closed()
    }
    /// Scan only needs Input. Output is checked when a batch starts.
    fn folders_ready(&self) -> bool {
        Path::new(self.input.trim()).is_dir()
    }
    fn inventory(&self) -> Option<&input::Inventory> {
        self.shared_inventory().map(|inventory| &**inventory)
    }
    fn shared_inventory(&self) -> Option<&Arc<input::Inventory>> {
        self.inventory
            .as_ref()
            .and_then(|(source, inventory)| (source == self.input.trim()).then_some(inventory))
    }
    fn scan_input(&mut self) {
        self.inventory = None;
        self.send(Command::ScanInput(self.config().input));
    }
    /// Ask the engine to list these archives of the inventory. Not through `send`: nothing
    /// waits for it (`Event::Handled` does not count it), so the inventory stays usable.
    fn list_archives(&mut self, archives: Vec<PathBuf>) {
        if archives.is_empty() {
            return;
        }
        let command = Command::ListArchives {
            archives,
            sevenzip: self.sevenzip.trim().into(),
            vault: self.vault.trim().into(),
        };
        if let Err(error) = self.engine.commands.send(command) {
            self.notice = Some((error.to_string(), true));
        }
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
                Event::MoveProgress {
                    done,
                    total,
                    bytes_done,
                    bytes_total,
                    current,
                    into_input,
                } => {
                    let stopping = self.moving.as_ref().is_some_and(|card| card.stopping);
                    self.moving = Some(MoveCard {
                        done,
                        total,
                        bytes_done,
                        bytes_total,
                        current,
                        into_input,
                        stopping,
                    });
                }
                Event::DropInspected {
                    request_id,
                    files,
                    bytes,
                    folders,
                    cross_volume,
                    collisions,
                    rejected,
                } => {
                    // Cancelled meanwhile: nothing waits for it.
                    if let Some(waiting) = &mut self.drop_move {
                        waiting.inspected = Some(DropInspected {
                            request_id,
                            files,
                            bytes,
                            folders,
                            cross_volume,
                            collisions,
                            rejected,
                        });
                    }
                }
                // The notice with the result and the new scan of Input follow.
                Event::MoveFinished { .. } => self.moving = None,
                Event::InputScanned { inventory, prompt } => {
                    self.archive_prompt = prompt && inventory.archive_sets > 0;
                    // Built once per scan; its folders start closed. Archives listed before
                    // and unchanged follow as `ArchiveListed`.
                    self.inventory_tree = inventory_tree::Tree::new(&inventory);
                    self.inventory = Some((self.input.trim().to_owned(), Arc::new(inventory)));
                }
                Event::ArchiveListing {
                    archive,
                    attempt,
                    total,
                    ..
                } => self.inventory_tree.listing(&archive, attempt, total),
                Event::ArchiveListed { archive, result } => {
                    self.inventory_tree.listed(&archive, &result);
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
                    let prev = self.prev_batch_state;
                    let next = batch.state;
                    self.prev_batch_state = Some(next);
                    if self.ui_prefs.open_output_on_finish
                        && matches!(prev, Some(BatchState::Running | BatchState::Finalizing))
                        && next == BatchState::Finished
                        && batch.config.output.is_dir()
                    {
                        let _ = open_folder(&batch.config.output);
                    }
                    self.batch = Some(*batch);
                }
                Event::Error(error) => {
                    // A drop still being counted was refused or could not be read: the
                    // confirmation would wait for nothing.
                    if self
                        .drop_move
                        .as_ref()
                        .is_some_and(|d| d.inspected.is_none())
                    {
                        self.drop_move = None;
                    }
                    self.notice = Some((error, true));
                }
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
    fn sync_window_title(&mut self, ctx: &egui::Context) {
        let lang = self.ui_prefs.language;
        let state = self.shown_state();
        let extracting = self.batch.as_ref().is_some_and(|s| s.extracting);
        let (queued, completed, failed, progress) = self.batch_counts_and_progress(extracting);

        if matches!(state, Some(BatchState::Running | BatchState::Pausing)) {
            if self.run_started.is_none() {
                self.run_started = Some((Instant::now(), progress));
            }
        } else {
            self.run_started = None;
        }

        let title = if !self.ui_prefs.show_title_progress {
            "Batch Mover".to_owned()
        } else if let Some(inv) = self.can_edit().then(|| self.inventory()).flatten() {
            if inv.archive_sets > 0 {
                i18n::archives_found_title(lang, inv.archive_sets)
            } else {
                "Batch Mover".to_owned()
            }
        } else {
            let pct = (progress.clamp(0.0, 1.0) * 100.0).round() as u32;
            match state {
                Some(BatchState::Running | BatchState::Pausing) => {
                    let eta = self.estimate_eta_text(progress, queued, completed);
                    i18n::running_title(pct, eta.as_deref())
                }
                Some(BatchState::Paused) => i18n::paused_title(lang, pct),
                Some(BatchState::Finalizing) => i18n::finalizing_title(lang).to_owned(),
                Some(BatchState::Finished) => i18n::finished_title(lang, completed, failed),
                _ => "Batch Mover".to_owned(),
            }
        };

        if title != self.last_window_title {
            self.last_window_title = title.clone();
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
        }
    }

    fn batch_counts_and_progress(&self, extracting: bool) -> (usize, usize, usize, f32) {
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
        let staged = counted(Some(&JobState::Staged));
        let failed = counted(Some(&JobState::Failed(String::new())));
        let done = completed + staged + failed;
        let partial: f32 = self
            .running_jobs()
            .iter()
            .filter_map(|job| self.file_progress(job))
            .sum();
        let progress = if queued == 0 {
            0.0
        } else {
            ((done as f32 + partial) / queued as f32).clamp(0.0, 1.0)
        };
        (queued, completed, failed, progress)
    }

    fn estimate_eta_text(&self, progress: f32, queued: usize, completed: usize) -> Option<String> {
        let running = self.running_jobs();
        if let [job] = running[..]
            && let Some(p) = self.live_progress(job)
            && let Some(eta) = p.eta_seconds
            && queued.saturating_sub(completed) <= 1
        {
            return Some(duration_text(eta));
        }
        let (started, start_prog) = self.run_started?;
        let elapsed = started.elapsed().as_secs_f32();
        let delta = progress - start_prog;
        if elapsed >= 3.0 && delta >= 0.02 && progress < 0.999 {
            let rem = (elapsed * (1.0 - progress) / delta).round().max(1.0) as u64;
            return Some(duration_text(rem));
        }
        None
    }

    fn header(&mut self, ctx: &egui::Context) {
        let s = i18n::tr(self.ui_prefs.language);
        let tools_ok = self
            .tools
            .status
            .iter()
            .all(|st| st.as_ref().is_none_or(|status| status.is_found()));
        let inventory = self.can_edit().then(|| self.inventory()).flatten();
        let state = self.shown_state();
        let active_step = if state == Some(BatchState::Finished) {
            3usize
        } else if matches!(
            state,
            Some(
                BatchState::Running
                    | BatchState::Pausing
                    | BatchState::Paused
                    | BatchState::Finalizing
            )
        ) {
            2
        } else if inventory.is_some() || state == Some(BatchState::Ready) {
            1
        } else {
            0
        };

        egui::TopBottomPanel::top("header")
            .frame(
                egui::Frame::new()
                    .fill(PANEL)
                    .inner_margin(egui::Margin::symmetric(14, 7)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    // Left: Sidebar toggle icon + 3-step pipeline pills (no duplicate logo/name!)
                    let (toggle_rect, toggle_resp) =
                        ui.allocate_exact_size(Vec2::splat(28.0), egui::Sense::click());
                    let bg = if toggle_resp.hovered() {
                        Color32::from_rgb(36, 51, 72)
                    } else {
                        CARD
                    };
                    let stroke = if toggle_resp.hovered() { BLUE } else { LINE };
                    ui.painter().rect(
                        toggle_rect,
                        6.0,
                        bg,
                        egui::Stroke::new(1.0_f32, stroke),
                        egui::StrokeKind::Inside,
                    );
                    let icon_rect = toggle_rect.shrink(7.0);
                    let icon_color = if self.ui_prefs.sidebar_collapsed {
                        MUTED
                    } else {
                        TEXT
                    };
                    ui.painter().rect_stroke(
                        icon_rect,
                        2.0,
                        egui::Stroke::new(1.3_f32, icon_color),
                        egui::StrokeKind::Inside,
                    );
                    let split_x = icon_rect.left() + icon_rect.width() * 0.36;
                    ui.painter().line_segment(
                        [
                            egui::pos2(split_x, icon_rect.top()),
                            egui::pos2(split_x, icon_rect.bottom()),
                        ],
                        egui::Stroke::new(1.3_f32, icon_color),
                    );
                    if toggle_resp
                        .on_hover_text(s.toggle_sidebar_tip)
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        self.ui_prefs.sidebar_collapsed = !self.ui_prefs.sidebar_collapsed;
                    }

                    ui.add_space(4.0);
                    ui.separator();
                    ui.add_space(4.0);

                    for (idx, label) in [s.step_setup, s.step_review, s.step_process]
                        .into_iter()
                        .enumerate()
                    {
                        let (color, bg_alpha, border_alpha) = if idx < active_step {
                            (GREEN, 0.12, 0.30)
                        } else if idx == active_step {
                            (BLUE, 0.14, 0.38)
                        } else {
                            (MUTED, 0.0, 0.0)
                        };
                        let text = if idx < active_step {
                            format!("✔ {label}")
                        } else {
                            label.to_owned()
                        };
                        egui::Frame::new()
                            .fill(if bg_alpha > 0.0 {
                                color.gamma_multiply(bg_alpha)
                            } else {
                                Color32::TRANSPARENT
                            })
                            .stroke(if border_alpha > 0.0 {
                                egui::Stroke::new(1.0_f32, color.gamma_multiply(border_alpha))
                            } else {
                                egui::Stroke::NONE
                            })
                            .corner_radius(12)
                            .inner_margin(egui::Margin::symmetric(9, 3))
                            .show(ui, |ui| {
                                ui.label(RichText::new(text).size(12.0).color(color));
                            });
                        if idx < 2 {
                            ui.label(RichText::new("›").size(12.0).color(MUTED));
                        }
                    }

                    // Right: Tools status, Logs, Settings (JetBrains style)
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let settings_btn = egui::Button::new(
                            RichText::new(format!("⚙  {}", s.top_settings))
                                .size(12.5)
                                .color(TEXT),
                        )
                        .fill(Color32::from_rgb(30, 44, 66))
                        .stroke(egui::Stroke::new(1.0_f32, BLUE.gamma_multiply(0.45)))
                        .min_size(Vec2::new(0.0, 28.0));
                        if tip(ui.add(settings_btn), s.top_settings_tip).clicked() {
                            self.settings_modal
                                .open_tab(settings_modal::SettingsTab::General);
                        }

                        let logs_btn =
                            egui::Button::new(RichText::new(s.top_logs).size(12.5).color(TEXT))
                                .min_size(Vec2::new(0.0, 28.0));
                        if tip(ui.add(logs_btn), s.top_logs_tip).clicked() {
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

                        let dot_color = if tools_ok { GREEN } else { AMBER };
                        let mut tools_job = egui::text::LayoutJob::default();
                        RichText::new("● ").size(11.0).color(dot_color).append_to(
                            &mut tools_job,
                            ui.style(),
                            egui::FontSelection::Default,
                            egui::Align::Center,
                        );
                        RichText::new(s.top_tools)
                            .size(12.5)
                            .color(if tools_ok { TEXT } else { AMBER })
                            .append_to(
                                &mut tools_job,
                                ui.style(),
                                egui::FontSelection::Default,
                                egui::Align::Center,
                            );
                        let tools_btn = egui::Button::new(tools_job).min_size(Vec2::new(0.0, 28.0));
                        let tools_tip = if tools_ok {
                            s.top_tools_tip_ok
                        } else {
                            s.top_tools_tip_warn
                        };
                        if tip(ui.add(tools_btn), tools_tip).clicked() {
                            self.settings_modal
                                .open_tab(settings_modal::SettingsTab::Tools);
                            self.check_tools();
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
        if self.ui_prefs.sidebar_collapsed {
            return;
        }
        let s = i18n::tr(self.ui_prefs.language);
        let enabled = self.can_edit();
        egui::SidePanel::left("setup")
            .resizable(true)
            .default_width(336.0)
            .width_range(304.0..=480.0)
            .frame(egui::Frame::new().fill(PANEL).inner_margin(0))
            .show(ctx, |ui| {
                // Quick runtime strip pinned at the bottom of the sidebar (editable anytime).
                egui::TopBottomPanel::bottom("sidebar_quick_strip")
                    .frame(
                        egui::Frame::new()
                            .fill(Color32::from_rgb(16, 22, 33))
                            .inner_margin(egui::Margin::symmetric(12, 8)),
                    )
                    .show_inside(ui, |ui| {
                        self.sidebar_quick_strip(ui);
                    });

                egui::Frame::new().inner_margin(12).show(ui, |ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                    ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
                    egui::ScrollArea::vertical()
                        .id_salt("setup_scroll")
                        .scroll_source(MOUSE_SCROLL)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            if !enabled {
                                egui::Frame::new()
                                    .fill(CARD)
                                    .stroke(egui::Stroke::new(1.0_f32, LINE))
                                    .corner_radius(6)
                                    .inner_margin(egui::Margin::symmetric(9, 6))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.label(
                                            RichText::new(format!("🔒 {}", s.sidebar_locked))
                                                .size(11.5)
                                                .color(MUTED),
                                        );
                                    });
                                ui.add_space(2.0);
                            }

                            // CARD 1: FOLDERS
                            ui.add_enabled_ui(enabled, |ui| {
                                compact_card(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        eyebrow(ui, s.sidebar_folders);
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                let arch_name = filename(Path::new(
                                                    self.archived_originals.trim(),
                                                ));
                                                let arrow =
                                                    if self.show_archived_path { "^" } else { "v" };
                                                let toggle = egui::Button::new(
                                                    RichText::new(format!(
                                                        "{}: {arch_name} {arrow}",
                                                        s.sidebar_archived_short
                                                    ))
                                                    .size(11.5)
                                                    .color(MUTED),
                                                )
                                                .frame(false);
                                                if tip(ui.add(toggle), s.sidebar_archived_tip)
                                                    .clicked()
                                                {
                                                    self.show_archived_path =
                                                        !self.show_archived_path;
                                                }
                                            },
                                        );
                                    });

                                    let default_archive = input::default_archived_originals(
                                        Path::new(self.input.trim()),
                                    );
                                    let follows_input = settings::override_of(
                                        &self.archived_originals,
                                        &default_archive,
                                    )
                                    .is_none();

                                    let source_err = compact_folder_field(
                                        ui,
                                        s.sidebar_source,
                                        &mut self.input,
                                        BLUE,
                                        s.sidebar_browse_tip,
                                        s.sidebar_open_tip,
                                        s.sidebar_missing_folder_tip,
                                    );
                                    if follows_input {
                                        self.archived_originals =
                                            display_path(&input::default_archived_originals(
                                                Path::new(self.input.trim()),
                                            ));
                                    }
                                    let dest_err = compact_folder_field(
                                        ui,
                                        s.sidebar_destination,
                                        &mut self.output,
                                        GREEN,
                                        s.sidebar_browse_tip,
                                        s.sidebar_open_tip,
                                        s.sidebar_missing_folder_tip,
                                    );
                                    let mut arch_err = None;
                                    if self.show_archived_path {
                                        ui.add_space(2.0);
                                        ui.separator();
                                        arch_err = compact_folder_field(
                                            ui,
                                            s.sidebar_archived_originals,
                                            &mut self.archived_originals,
                                            AMBER,
                                            s.sidebar_browse_tip,
                                            s.sidebar_open_tip,
                                            s.sidebar_missing_folder_tip,
                                        );
                                    }
                                    if let Some(error) = [source_err, dest_err, arch_err]
                                        .into_iter()
                                        .flatten()
                                        .next()
                                    {
                                        self.notice = Some((error, true));
                                    }
                                });
                            });

                            ui.add_space(3.0);

                            // CARD 2: CONVERSION
                            ui.add_enabled_ui(enabled, |ui| {
                                compact_card(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        eyebrow(ui, s.sidebar_conversion);
                                        badge(
                                            ui,
                                            if self.convert {
                                                "JPG · MP4"
                                            } else {
                                                s.sidebar_copy_only
                                            },
                                            if self.convert { BLUE } else { MUTED },
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                tip(
                                                    toggle_switch(ui, &mut self.convert),
                                                    s.sidebar_convert_tip,
                                                );
                                            },
                                        );
                                    });

                                    if self.convert {
                                        ui.add_space(2.0);
                                        // JPEG Quality single row
                                        ui.allocate_ui_with_layout(
                                            Vec2::new(ui.available_width(), 24.0),
                                            egui::Layout::left_to_right(egui::Align::Center),
                                            |ui| {
                                                ui.label(
                                                    RichText::new(s.sidebar_jpeg_quality)
                                                        .size(12.5)
                                                        .color(TEXT),
                                                );
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        ui.label(
                                                            RichText::new(format!(
                                                                "{}%",
                                                                self.quality
                                                            ))
                                                            .size(12.5)
                                                            .color(BLUE)
                                                            .strong(),
                                                        );
                                                        sleek_slider(
                                                            ui,
                                                            &mut self.quality,
                                                            1..=100,
                                                        );
                                                    },
                                                );
                                            },
                                        );

                                        // Max size single row
                                        ui.allocate_ui_with_layout(
                                            Vec2::new(ui.available_width(), 26.0),
                                            egui::Layout::left_to_right(egui::Align::Center),
                                            |ui| {
                                                ui.label(
                                                    RichText::new(s.sidebar_max_size)
                                                        .size(12.5)
                                                        .color(TEXT),
                                                );
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        ui.add(
                                                            egui::DragValue::new(&mut self.height)
                                                                .range(1..=20000)
                                                                .suffix(" px")
                                                                .speed(10.0),
                                                        );
                                                        ui.label(RichText::new("×").color(MUTED));
                                                        ui.add(
                                                            egui::DragValue::new(&mut self.width)
                                                                .range(1..=20000)
                                                                .suffix(" px")
                                                                .speed(10.0),
                                                        );
                                                    },
                                                );
                                            },
                                        );

                                        // Video preset dropdown (shows clean preset name!) + custom browse
                                        if self.preset_name.0 != self.preset {
                                            self.preset_name = (
                                                self.preset.clone(),
                                                preset_name(Path::new(&self.preset)),
                                            );
                                        }
                                        let current_preset =
                                            self.preset_name.1.clone().unwrap_or_else(|| {
                                                filename(Path::new(&self.preset))
                                            });
                                        ui.allocate_ui_with_layout(
                                            Vec2::new(ui.available_width(), 28.0),
                                            egui::Layout::left_to_right(egui::Align::Center),
                                            |ui| {
                                                ui.label(
                                                    RichText::new(s.sidebar_video_preset)
                                                        .size(12.5)
                                                        .color(TEXT),
                                                );
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        let browse = ui.add(
                                                            egui::Button::new("…")
                                                                .min_size(Vec2::new(28.0, 26.0)),
                                                        );
                                                        if tip(browse, s.sidebar_preset_browse_tip)
                                                            .clicked()
                                                        {
                                                            let mut dialog = rfd::FileDialog::new()
                                                                .set_title(s.sidebar_video_preset)
                                                                .add_filter(
                                                                    "HandBrake preset",
                                                                    &["json"],
                                                                );
                                                            let field =
                                                                Path::new(self.preset.trim());
                                                            let dir = if !field.is_file()
                                                                && self.presets.is_dir()
                                                            {
                                                                Some(self.presets.as_path())
                                                            } else {
                                                                field
                                                                    .ancestors()
                                                                    .find(|p| p.is_dir())
                                                            };
                                                            if let Some(d) = dir {
                                                                dialog = dialog.set_directory(d);
                                                            }
                                                            if let Some(p) = dialog.pick_file() {
                                                                self.preset = display_path(&p);
                                                            }
                                                        }
                                                        let combo_w =
                                                            ui.available_width().clamp(90.0, 178.0);
                                                        egui::ComboBox::from_id_salt(
                                                            "sidebar_video_preset",
                                                        )
                                                        .width(combo_w)
                                                        .selected_text(
                                                            RichText::new(&current_preset)
                                                                .color(BLUE)
                                                                .size(12.0),
                                                        )
                                                        .show_ui(ui, |ui| {
                                                            for (name, path) in
                                                                &self.bundled_presets
                                                            {
                                                                let p_str = display_path(path);
                                                                if ui
                                                                    .selectable_label(
                                                                        self.preset == p_str,
                                                                        name,
                                                                    )
                                                                    .clicked()
                                                                {
                                                                    self.preset = p_str;
                                                                }
                                                            }
                                                        })
                                                        .response
                                                        .on_hover_text(&self.preset);
                                                    },
                                                );
                                            },
                                        );
                                    } else {
                                        egui::Frame::new()
                                            .fill(PANEL)
                                            .stroke(egui::Stroke::new(1.0_f32, LINE))
                                            .corner_radius(5)
                                            .inner_margin(egui::Margin::symmetric(8, 6))
                                            .show(ui, |ui| {
                                                ui.set_width(ui.available_width());
                                                ui.label(
                                                    RichText::new(s.sidebar_copy_note)
                                                        .size(12.0)
                                                        .color(MUTED),
                                                );
                                            });
                                    }
                                });
                            });

                            ui.add_space(3.0);

                            // CARD 3: OPTIONS & ARCHIVES
                            compact_card(ui, |ui| {
                                ui.add_enabled_ui(enabled, |ui| {
                                    eyebrow(ui, s.sidebar_options);
                                    ui.add_space(1.0);
                                    option_row(
                                        ui,
                                        &mut self.flatten,
                                        s.sidebar_flatten,
                                        Some(s.sidebar_flatten_hint),
                                        s.sidebar_flatten_tip,
                                    );
                                    option_row(
                                        ui,
                                        &mut self.rename,
                                        s.sidebar_rename,
                                        Some("Album 1.jpg"),
                                        s.sidebar_rename_tip,
                                    );
                                    let mut always = true;
                                    let keep = if self.convert {
                                        &mut self.keep_modified_time
                                    } else {
                                        &mut always
                                    };
                                    ui.add_enabled_ui(self.convert, |ui| {
                                        check(ui, keep, s.sidebar_keep_date)
                                            .on_hover_text(s.sidebar_keep_date_tip)
                                            .on_disabled_hover_text(
                                                s.sidebar_keep_date_disabled_tip,
                                            );
                                    });
                                    tip(
                                        check(
                                            ui,
                                            &mut self.start_after_extract,
                                            s.sidebar_auto_start,
                                        ),
                                        s.sidebar_auto_start_tip,
                                    );
                                });

                                ui.add_space(2.0);
                                ui.separator();
                                ui.add_space(2.0);

                                // Always editable even while a queue is active!
                                self.vault_view.refresh(&self.vault);
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("🔑").size(13.0).color(AMBER));
                                    ui.label(
                                        RichText::new(s.sidebar_passwords).size(12.5).color(TEXT),
                                    );
                                    match &self.vault_view.loaded {
                                        Ok(count) => {
                                            badge(ui, &count.to_string(), BLUE);
                                        }
                                        Err(_) => {
                                            badge(ui, "!", RED);
                                        }
                                    }
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            let manage = egui::Button::new(
                                                RichText::new(s.sidebar_manage)
                                                    .size(12.5)
                                                    .color(BLUE),
                                            )
                                            .frame(false);
                                            if ui
                                                .add(manage)
                                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                                .clicked()
                                            {
                                                self.settings_modal.open_tab(
                                                    settings_modal::SettingsTab::Archives,
                                                );
                                            }
                                        },
                                    );
                                });
                            });
                            ui.add_space(6.0);
                        });
                });
            });
    }

    fn sidebar_quick_strip(&mut self, ui: &mut egui::Ui) {
        let s = i18n::tr(self.ui_prefs.language);
        let running = self
            .batch
            .as_ref()
            .is_some_and(|st| matches!(st.state, BatchState::Running | BatchState::Pausing));
        let scheduled = self.pending_shutdown.is_some();

        ui.columns(3, |cols| {
            // 1. Parallel cycle button
            let parallel_lbl = match (self.parallel, self.limit.filter(|_| running)) {
                (Parallel::Auto, Some((lim, _))) => format!("Auto ({lim})"),
                (Parallel::Auto, None) => "Auto".to_owned(),
                (Parallel::Fixed(n), _) => format!("{n}×"),
            };
            let p_btn =
                egui::Button::new(dot_label(cols[0].style(), "⚡ ", BLUE, &parallel_lbl, TEXT))
                    .fill(CARD)
                    .min_size(Vec2::new(cols[0].available_width(), 28.0));
            if tip(cols[0].add(p_btn), s.quick_parallel_tip).clicked() {
                self.parallel = match self.parallel {
                    Parallel::Auto => Parallel::Fixed(2),
                    Parallel::Fixed(2) => Parallel::Fixed(4),
                    Parallel::Fixed(4) => Parallel::Fixed(8),
                    Parallel::Fixed(_) => Parallel::Auto,
                };
                if self.batch.is_some() {
                    self.send(Command::SetParallel(self.parallel));
                }
            }

            // 2. Sound toggle button
            let (sound_lbl, sound_dot, sound_txt) = if self.sound.enabled {
                (s.quick_sound_on, GREEN, TEXT)
            } else {
                (s.quick_sound_off, MUTED, MUTED)
            };
            let s_btn = egui::Button::new(dot_label(
                cols[1].style(),
                "● ",
                sound_dot,
                sound_lbl,
                sound_txt,
            ))
            .fill(CARD)
            .min_size(Vec2::new(cols[1].available_width(), 28.0));
            if tip(cols[1].add(s_btn), s.quick_sound_tip).clicked() {
                self.sound.enabled = !self.sound.enabled;
            }

            // 3. Shutdown toggle button
            let (sd_lbl, sd_dot, sd_txt) = if scheduled {
                (s.quick_shutdown_scheduled.to_owned(), AMBER, AMBER)
            } else if self.shutdown.enabled {
                (format!("{}m", self.shutdown.delay_minutes), AMBER, AMBER)
            } else {
                (s.quick_shutdown_off.to_owned(), MUTED, MUTED)
            };
            let sd_btn =
                egui::Button::new(dot_label(cols[2].style(), "● ", sd_dot, &sd_lbl, sd_txt))
                    .fill(CARD)
                    .stroke(egui::Stroke::new(
                        1.0_f32,
                        if self.shutdown.enabled || scheduled {
                            AMBER.gamma_multiply(0.55)
                        } else {
                            LINE
                        },
                    ))
                    .min_size(Vec2::new(cols[2].available_width(), 28.0));
            if tip(
                cols[2].add_enabled(!scheduled, sd_btn),
                s.quick_shutdown_tip,
            )
            .clicked()
            {
                self.shutdown.enabled = !self.shutdown.enabled;
                if self.batch.is_some() {
                    self.send(Command::SetShutdown(self.shutdown));
                }
            }
        });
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
        let s = i18n::tr(self.ui_prefs.language);
        egui::TopBottomPanel::bottom("actions")
            .frame(
                egui::Frame::new()
                    .fill(PANEL)
                    .inner_margin(egui::Margin::symmetric(16, 10)),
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
                        .inner_margin(8)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new(message).color(if *error { RED } else { TEXT }));
                        });
                    ui.add_space(4.0);
                }
                let state = self.shown_state();
                let failed = self.batch.as_ref().map_or(0, Session::failed);
                let retryable = self.batch.as_ref().map_or(0, Session::retryable);
                let extracting = self.batch.as_ref().is_some_and(|st| st.extracting);
                let extraction_only = self
                    .batch
                    .as_ref()
                    .is_some_and(|st| st.archive_setup.is_some());
                let inventory_archives = self
                    .can_edit()
                    .then(|| self.inventory().map(|scan| scan.archive_sets))
                    .flatten();
                let not_set_up = self.not_set_up();
                let failed_archives = self.batch.as_ref().map_or(0, |st| {
                    st.archives()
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
                let moving = self.moving.as_ref().map(|card| {
                    (
                        card.title(s).to_owned(),
                        i18n::move_progress(
                            self.ui_prefs.language,
                            card.done,
                            card.total,
                            card.bytes_done,
                            card.bytes_total,
                        ),
                    )
                });
                let (title, hint): (String, String) = match (moving.or(pausing), state) {
                    (Some(text), _) => text,
                    (None, state) => match state {
                        Some(BatchState::Running) if extracting => (
                            s.status_extracting_title.into(),
                            s.status_extracting_detail.into(),
                        ),
                        Some(BatchState::Paused) if extracting => (
                            s.status_paused_extract_title.into(),
                            s.status_paused_extract_detail.into(),
                        ),
                        Some(BatchState::Ready | BatchState::Finished)
                            if not_set_up > 0 && inventory_archives.is_none() =>
                        {
                            (
                                if state == Some(BatchState::Ready) {
                                    s.status_ready_title
                                } else {
                                    s.status_finished_title
                                }
                                .into(),
                                s.status_not_setup_detail.into(),
                            )
                        }
                        Some(BatchState::Ready) if failed_archives > 0 => (
                            s.status_ready_title.into(),
                            if extraction_only {
                                s.status_failed_archives_extract_only
                            } else {
                                s.status_failed_archives_detail
                            }
                            .into(),
                        ),
                        Some(BatchState::Finalizing) => (
                            s.status_finalizing_title.into(),
                            s.status_finalizing_detail.into(),
                        ),
                        Some(BatchState::Running) => (
                            s.status_running_title.into(),
                            s.status_running_detail.into(),
                        ),
                        Some(BatchState::Paused) => {
                            (s.status_paused_title.into(), s.status_paused_detail.into())
                        }
                        Some(BatchState::Ready) => {
                            (s.status_ready_title.into(), s.status_ready_detail.into())
                        }
                        Some(BatchState::Finished) if inventory_archives.is_none() => (
                            s.status_finished_title.into(),
                            match self.batch.as_ref().and_then(Session::sizes) {
                                Some(sizes) => format!(
                                    "{} {}",
                                    i18n::finished_sizes(self.ui_prefs.language, sizes),
                                    s.status_finished_detail
                                ),
                                None => s.status_finished_detail.into(),
                            },
                        ),
                        _ if inventory_archives.is_some_and(|count| count > 0) => (
                            s.status_inv_archives_title.into(),
                            s.status_inv_archives_detail.into(),
                        ),
                        _ if inventory_archives == Some(0) => (
                            s.status_inv_scanned_title.into(),
                            s.status_inv_scanned_detail.into(),
                        ),
                        _ if self.folders_ready() => (
                            s.status_ready_scan_title.into(),
                            s.status_ready_scan_detail.into(),
                        ),
                        _ => (s.status_unset_title.into(), s.status_unset_detail.into()),
                    },
                };
                let status = match state {
                    _ if self.moving.is_some() => BLUE,
                    _ if inventory_archives.is_some_and(|count| count > 0) => AMBER,
                    _ if inventory_archives == Some(0) => BLUE,
                    Some(state) => batch_label(state, extracting).1,
                    None if self.folders_ready() => BLUE,
                    None => MUTED,
                };
                let full_status = format!("{title} · {hint}");
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        self.batch_workflow_buttons(ui, state, inventory_archives, extraction_only);
                        if matches!(state, Some(BatchState::Running | BatchState::Pausing))
                            && tip(
                                ui.add_enabled(
                                    !self.pending && self.force_stop.is_none(),
                                    egui::Button::new(RichText::new(s.force_stop).color(AMBER))
                                        .min_size(Vec2::new(0.0, 32.0)),
                                ),
                                FORCE_STOP_TIP,
                            )
                            .clicked()
                        {
                            let running: Vec<_> =
                                self.running_jobs().iter().map(|job| job.id).collect();
                            if !running.is_empty() {
                                if self.ui_prefs.confirm_force_stop {
                                    self.force_stop = Some(running);
                                } else {
                                    self.send(Command::StopAndRequeue);
                                }
                            }
                        }
                        if matches!(state, Some(BatchState::Ready | BatchState::Paused))
                            && tip(
                                ui.add_enabled(
                                    !self.busy(),
                                    egui::Button::new(s.edit_setup).min_size(Vec2::new(0.0, 32.0)),
                                ),
                                EDIT_SETUP_TIP,
                            )
                            .clicked()
                        {
                            self.send(Command::CloseQueue);
                        }
                        let retry_shown =
                            matches!(state, Some(BatchState::Finished | BatchState::Paused))
                                && failed > 0
                                || state == Some(BatchState::Ready) && retryable > 0;
                        let replan = failed_archives > 0
                            && self.batch.as_ref().is_some_and(Session::replannable);
                        if retry_shown
                            && tip(
                                ui.add_enabled(
                                    !self.busy() && retryable > 0,
                                    egui::Button::new(s.retry_failed)
                                        .min_size(Vec2::new(0.0, 32.0)),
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
                            self.vault_hint = None;
                        }
                        if not_set_up > 0
                            && matches!(
                                state,
                                Some(BatchState::Ready | BatchState::Finished | BatchState::Paused)
                            )
                            && ui
                                .add_enabled(
                                    !self.pending,
                                    egui::Button::new(s.setup_tools).min_size(Vec2::new(0.0, 32.0)),
                                )
                                .on_hover_text(
                                    "Download or locate the missing tool, then Retry failed.",
                                )
                                .clicked()
                        {
                            self.open_tools("not_set_up");
                        }
                        if matches!(state, Some(BatchState::Finished | BatchState::Paused))
                            && let Some(output) =
                                self.batch.as_ref().map(|st| st.config.output.clone())
                            && ui
                                .add_enabled(
                                    output.is_dir(),
                                    egui::Button::new(RichText::new("🗁").size(16.0))
                                        .min_size(Vec2::new(36.0, 32.0)),
                                )
                                .on_hover_text(s.open_output_tip)
                                .on_disabled_hover_text(s.sidebar_missing_folder_tip)
                                .clicked()
                            && let Err(error) = open_folder(&output)
                        {
                            self.notice = Some((
                                format!("Cannot open {}: {error}", display_path(&output)),
                                true,
                            ));
                        }
                        if self.can_edit()
                            && self.checkpoint.is_file()
                            && ui
                                .add(
                                    egui::Button::new(s.restore_queue)
                                        .min_size(Vec2::new(0.0, 32.0)),
                                )
                                .clicked()
                        {
                            self.restore();
                        }
                        if self.busy() {
                            ui.spinner();
                        }

                        // Left: single-line status dot + title · hint (using remaining width)
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            let (dot, _) =
                                ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
                            ui.painter().circle_filled(dot.center(), 4.5, status);
                            let mut job = egui::text::LayoutJob::default();
                            RichText::new(&title)
                                .size(13.0)
                                .strong()
                                .color(TEXT)
                                .append_to(
                                    &mut job,
                                    ui.style(),
                                    egui::FontSelection::Default,
                                    egui::Align::Center,
                                );
                            RichText::new(format!("  ·  {hint}"))
                                .size(12.0)
                                .color(MUTED)
                                .append_to(
                                    &mut job,
                                    ui.style(),
                                    egui::FontSelection::Default,
                                    egui::Align::Center,
                                );
                            ui.add(egui::Label::new(job).truncate())
                                .on_hover_text(full_status);
                        });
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
        let s = i18n::tr(self.ui_prefs.language);
        if let Some(archive_count) = inventory_archives {
            if archive_count > 0 {
                if ui
                    .add_enabled(
                        !self.archived_originals.trim().is_empty(),
                        primary(s.extract_archives).min_size(Vec2::new(136.0, 32.0)),
                    )
                    .on_disabled_hover_text("Choose an Archived originals folder.")
                    .clicked()
                {
                    self.extract_archives();
                }
                ui.add_enabled(
                    false,
                    egui::Button::new(s.start_batch).min_size(Vec2::new(0.0, 32.0)),
                )
                .on_disabled_hover_text("Extract all archives in Input first.");
            } else if ui
                .add_enabled(
                    !self.output.trim().is_empty(),
                    primary(s.start_batch).min_size(Vec2::new(136.0, 32.0)),
                )
                .on_disabled_hover_text("Choose an Output folder.")
                .clicked()
            {
                self.start_batch();
            }
            if ui
                .add(egui::Button::new(s.rescan).min_size(Vec2::new(0.0, 32.0)))
                .clicked()
            {
                self.scan_input();
            }
            return;
        }
        if extraction_only && state == Some(BatchState::Ready) {
            ui.add_enabled(
                false,
                primary(s.start_batch).min_size(Vec2::new(136.0, 32.0)),
            )
            .on_disabled_hover_text("Retry the failed archives first.");
            return;
        }
        let action = Primary::of(state, self.can_edit());
        // Idle state already renders the single primary Scan input CTA in empty_state;
        // omit the duplicate Scan button in the footer while folders are ready and no batch exists.
        if action == Primary::Scan && self.batch.is_none() && self.folders_ready() {
            return;
        }
        let enabled =
            action.enabled() && !self.busy() && (action != Primary::Scan || self.folders_ready());
        let label = match action {
            Primary::Scan => s.scan_input,
            Primary::Start => s.start_batch,
            Primary::Resume => s.resume,
            Primary::Pause => s.pause,
            Primary::Pausing => s.pausing,
            Primary::Wait => action.label(),
        };
        if tip(
            ui.add_enabled(enabled, primary(label).min_size(Vec2::new(136.0, 32.0))),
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
        let s = i18n::tr(self.ui_prefs.language);
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(BG).inner_margin(0))
            .show(ctx, |ui| {
                // Still shown while its files move, with the move's progress in its banner.
                let inventory = (self.can_edit() || self.moving.is_some() && self.queue_closed())
                    .then(|| self.shared_inventory().cloned())
                    .flatten();
                let extracting = self.batch.as_ref().is_some_and(|st| st.extracting);
                let total = self.batch.as_ref().map_or(0, |st| st.jobs.len());
                let state = self.shown_state();
                let (queued, completed, failed_count, progress) =
                    self.batch_counts_and_progress(extracting);
                let failed_total = self.batch.as_ref().map_or(0, Session::failed);
                let in_archives = self.inventory_tree.in_archives();

                ui.spacing_mut().item_spacing = Vec2::ZERO;

                // 1. Unified Flush Workspace Toolbar (matches HTML prototype)
                egui::Frame::new()
                    .fill(INPUT_BG)
                    .inner_margin(egui::Margin::symmetric(18, 9))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing = Vec2::new(6.0, 0.0);
                        ui.horizontal(|ui| {
                            if let Some(inv) = &inventory {
                                ui.label(RichText::new(s.inv_title).size(13.5).strong());
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new(i18n::items_found(
                                        self.ui_prefs.language,
                                        inv.entries.len(),
                                    ))
                                    .size(12.0)
                                    .color(MUTED),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let lang = self.ui_prefs.language;
                                        // What the listed archives hold, beside Input's own.
                                        let (more_bytes, more_media) = in_archives
                                            .map(|a| {
                                                (
                                                    format!(
                                                        " {}",
                                                        i18n::in_archives(
                                                            lang,
                                                            &archive::size(a.bytes)
                                                        )
                                                    ),
                                                    format!(
                                                        " {}",
                                                        i18n::in_archives(
                                                            lang,
                                                            &(a.images + a.videos).to_string()
                                                        )
                                                    ),
                                                )
                                            })
                                            .unwrap_or_default();
                                        let total_bytes = inv.image_bytes + inv.video_bytes;
                                        ui.label(
                                            RichText::new(format!(
                                                "{}{more_bytes}",
                                                archive::size(total_bytes)
                                            ))
                                            .size(12.0)
                                            .color(MUTED),
                                        );
                                        badge(
                                            ui,
                                            &format!(
                                                "{} {} · {} {}{more_media}",
                                                inv.images, s.tab_images, inv.videos, s.tab_videos
                                            ),
                                            BLUE,
                                        );
                                        if inv.archive_sets > 0 {
                                            badge(
                                                ui,
                                                &format!("{} {}", inv.archive_sets, s.all_archives),
                                                AMBER,
                                            );
                                        }
                                    },
                                );
                            } else {
                                let tabs: &[(Filter, &str)] = if extracting {
                                    if matches!(self.filter, Filter::Images | Filter::Videos) {
                                        self.filter = Filter::All;
                                    }
                                    &[
                                        (Filter::All, s.tab_all_archives),
                                        (Filter::Failed, s.tab_failed),
                                    ]
                                } else {
                                    &[
                                        (Filter::All, s.tab_all),
                                        (Filter::Images, s.tab_images),
                                        (Filter::Videos, s.tab_videos),
                                        (Filter::Failed, s.tab_failed),
                                    ]
                                };
                                for &(filter, name) in tabs {
                                    let n = self.overview.total(filter);
                                    let active = self.filter == filter;
                                    let mut text = egui::text::LayoutJob::default();
                                    RichText::new(format!("{name}  "))
                                        .size(12.5)
                                        .color(if active { TEXT } else { MUTED })
                                        .append_to(
                                            &mut text,
                                            ui.style(),
                                            egui::FontSelection::Default,
                                            egui::Align::Center,
                                        );
                                    RichText::new(n.to_string())
                                        .size(11.5)
                                        .color(if filter == Filter::Failed && n > 0 {
                                            AMBER
                                        } else if active {
                                            BLUE
                                        } else {
                                            Color32::from_rgb(94, 114, 142)
                                        })
                                        .append_to(
                                            &mut text,
                                            ui.style(),
                                            egui::FontSelection::Default,
                                            egui::Align::Center,
                                        );
                                    let btn = egui::Button::new(text)
                                        .fill(if active {
                                            Color32::from_rgb(34, 52, 79)
                                        } else {
                                            Color32::TRANSPARENT
                                        })
                                        .stroke(if active {
                                            egui::Stroke::new(
                                                1.0_f32,
                                                Color32::from_rgb(56, 84, 125),
                                            )
                                        } else {
                                            egui::Stroke::NONE
                                        })
                                        .corner_radius(6)
                                        .min_size(Vec2::new(0.0, 26.0));
                                    if ui
                                        .add(btn)
                                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                                        .clicked()
                                    {
                                        self.filter = filter;
                                    }
                                }

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if total == 0 {
                                            ui.label(
                                                RichText::new(s.queue_empty)
                                                    .size(12.0)
                                                    .color(Color32::from_rgb(94, 114, 142)),
                                            );
                                        } else {
                                            if self.nav.current().is_none() {
                                                ui.add_sized(
                                                    [148.0, 26.0],
                                                    egui::TextEdit::singleline(
                                                        &mut self.folder_search,
                                                    )
                                                    .hint_text(s.filter_folders_hint)
                                                    .vertical_align(egui::Align::Center),
                                                );
                                            }
                                            if failed_total > 0 {
                                                badge(
                                                    ui,
                                                    &i18n::failed_pill(
                                                        self.ui_prefs.language,
                                                        failed_total,
                                                    ),
                                                    AMBER,
                                                );
                                            }
                                            badge(
                                                ui,
                                                &i18n::done_pill(
                                                    self.ui_prefs.language,
                                                    completed,
                                                    queued,
                                                ),
                                                GREEN,
                                            );
                                        }
                                    },
                                );
                            }
                        });
                    });

                ui.add(egui::Separator::default().spacing(0.0));

                if let Some(inv) = &inventory {
                    egui::Frame::new().inner_margin(16).show(ui, |ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(8.0, 7.0);
                        self.inventory_summary(ui, inv);
                    });
                    return;
                }

                // 2. Slim Live Progress Strip (only when a queue is loaded)
                if total > 0 {
                    let mut show_current = None;
                    let mut view_errors = false;
                    egui::Frame::new()
                        .fill(Color32::from_rgb(19, 27, 40))
                        .inner_margin(egui::Margin::symmetric(18, 9))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.spacing_mut().item_spacing = Vec2::new(8.0, 5.0);
                            let bar_color =
                                if state == Some(BatchState::Finished) && failed_count == 0 {
                                    GREEN
                                } else {
                                    BLUE
                                };
                            ui.add(
                                egui::ProgressBar::new(progress)
                                    .fill(bar_color)
                                    .desired_height(5.0),
                            );
                            let done =
                                completed + self.batch_counts_staged(extracting) + failed_count;
                            let running = self.running_job();
                            let live = running.and_then(|job| self.live_progress(job));
                            let folders = self.batch.as_ref().map_or(0, |st| st.folders.len());
                            let skipped_info = self.batch.as_ref().and_then(|st| {
                                let note = skipped_note(&st.skipped)?;
                                let paths: Vec<_> = st
                                    .skipped
                                    .iter()
                                    .take(20)
                                    .map(|p| display_path(p))
                                    .collect();
                                let hover = format!(
                                    "Not copied:\n{}{}",
                                    paths.join("\n"),
                                    if st.skipped.len() > paths.len() {
                                        "\n…"
                                    } else {
                                        ""
                                    }
                                );
                                Some((note, hover))
                            });
                            let spinning = self.spinning();
                            let current = self.current_job();

                            ui.horizontal(|ui| {
                                if let Some((job, current)) = current {
                                    let doing = match current.step {
                                        Step::Convert if current.kind == Kind::Copy => "Copying",
                                        Step::Convert if current.kind == Kind::Archive => {
                                            "Extracting"
                                        }
                                        Step::Convert => "Converting",
                                        Step::Metadata => "Restoring date",
                                    };
                                    let in_flight = self.running_jobs();
                                    let mut text = if in_flight.len() > 1 {
                                        let mode = match self.limit {
                                            Some((limit, true)) => format!(" · auto ({limit})"),
                                            Some((limit, false)) => format!(" · {limit}×"),
                                            None => String::new(),
                                        };
                                        format!(
                                            "{doing} {} files{mode} · {}",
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

                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            let show = egui::Button::new(
                                                RichText::new(s.show_current)
                                                    .size(11.5)
                                                    .color(BLUE),
                                            )
                                            .small();
                                            if tip(ui.add(show), s.show_current_tip).clicked() {
                                                show_current = Some(job.id);
                                            }
                                            if failed_total > 0
                                                && state == Some(BatchState::Finished)
                                            {
                                                let err_btn = egui::Button::new(
                                                    RichText::new(s.view_errors)
                                                        .size(11.5)
                                                        .color(AMBER),
                                                )
                                                .small();
                                                if ui.add(err_btn).clicked() {
                                                    view_errors = true;
                                                }
                                            }
                                            ui.with_layout(
                                                egui::Layout::left_to_right(egui::Align::Center),
                                                |ui| {
                                                    spinner(ui, spinning);
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(text)
                                                                .size(12.0)
                                                                .color(BLUE),
                                                        )
                                                        .truncate(),
                                                    )
                                                    .on_hover_text(hover);
                                                },
                                            );
                                        },
                                    );
                                } else {
                                    let mut summary = format!("{done}/{queued}");
                                    if folders > 0 {
                                        summary.push_str(&format!(" · {folders} empty folder(s)"));
                                    }
                                    ui.label(RichText::new(summary).size(12.0).color(MUTED));
                                    if let Some((note, hover)) = &skipped_info {
                                        ui.label(
                                            RichText::new(format!("· {note}"))
                                                .size(12.0)
                                                .color(MUTED),
                                        )
                                        .on_hover_text(hover);
                                    }
                                    if failed_total > 0 && state == Some(BatchState::Finished) {
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                let err_btn = egui::Button::new(
                                                    RichText::new(s.view_errors)
                                                        .size(11.5)
                                                        .color(AMBER),
                                                )
                                                .small();
                                                if ui.add(err_btn).clicked() {
                                                    view_errors = true;
                                                }
                                            },
                                        );
                                    }
                                }
                            });
                        });
                    if let Some(id) = show_current {
                        self.show_current(id);
                    }
                    if view_errors {
                        self.filter = Filter::Failed;
                        self.nav.back();
                    }
                    ui.add(egui::Separator::default().spacing(0.0));
                }

                // 3. Body: Empty state or Queue list
                egui::Frame::new().inner_margin(16).show(ui, |ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(8.0, 7.0);
                    if total == 0 {
                        // Dropped items moving into an Input that was not scanned yet.
                        if self.moving.is_some() {
                            self.move_card(ui);
                            ui.add_space(8.0);
                        }
                        self.empty_state(ui);
                    } else {
                        self.queue(ui);
                    }
                });
            });
    }

    fn batch_counts_staged(&self, extracting: bool) -> usize {
        self.batch.as_ref().map_or(0, |st| {
            st.jobs
                .iter()
                .filter(|j| (j.kind == Kind::Archive) == extracting)
                .filter(|j| j.state == JobState::Staged)
                .count()
        })
    }

    fn inventory_summary(&mut self, ui: &mut egui::Ui, inventory: &input::Inventory) {
        let s = i18n::tr(self.ui_prefs.language);
        // A move runs: its card first, at the top of the workspace.
        if self.moving.is_some() {
            self.move_card(ui);
            ui.add_space(8.0);
        }
        if inventory.archive_sets > 0 {
            egui::Frame::new()
                .fill(AMBER.gamma_multiply(0.10))
                .stroke(egui::Stroke::new(1.0_f32, AMBER.gamma_multiply(0.38)))
                .corner_radius(7)
                .inner_margin(egui::Margin::symmetric(12, 9))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let lang = self.ui_prefs.language;
                    let list_all = self.inventory_tree.list_all();
                    let running = list_all.is_some_and(|l| l.running);
                    // While List all runs its progress, after it what failed; otherwise the
                    // usual hint.
                    let detail = match list_all {
                        Some(l) if l.running => i18n::listing_all(lang, l.done, l.total),
                        Some(l) => i18n::listing_failed(lang, l.need_password, l.failed)
                            .unwrap_or_else(|| s.inv_media_inside_archives.to_owned()),
                        None => s.inv_media_inside_archives.to_owned(),
                    };
                    let failed = list_all.is_some_and(|l| !l.running && l.done > 0)
                        && detail != s.inv_media_inside_archives;
                    let mut clicked = None;
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new(i18n::archives_need_extract_banner(
                                    lang,
                                    inventory.archive_sets,
                                ))
                                .size(12.5)
                                .strong()
                                .color(AMBER),
                            );
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                if running {
                                    spinner(ui, true);
                                }
                                ui.label(RichText::new(&detail).size(11.5).color(if failed {
                                    AMBER
                                } else {
                                    MUTED
                                }));
                            });
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_enabled(
                                    !self.archived_originals.trim().is_empty(),
                                    egui::Button::new(
                                        RichText::new(s.inv_archives_banner_action)
                                            .size(12.0)
                                            .strong()
                                            .color(Color32::from_rgb(23, 18, 8)),
                                    )
                                    .fill(AMBER)
                                    .min_size(Vec2::new(0.0, 28.0)),
                                )
                                .clicked()
                            {
                                clicked = Some(BannerClick::Extract);
                            }
                            if running {
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(s.inv_listing_stop).size(12.0),
                                        )
                                        .min_size(Vec2::new(0.0, 28.0)),
                                    )
                                    .clicked()
                                {
                                    clicked = Some(BannerClick::StopListing);
                                }
                            } else if self.inventory_tree.has_sets() {
                                let enabled = !self.busy() && self.inventory_tree.can_list_all();
                                if ui
                                    .add_enabled(
                                        enabled,
                                        egui::Button::new(RichText::new(s.inv_list_all).size(12.0))
                                            .min_size(Vec2::new(0.0, 28.0)),
                                    )
                                    .on_hover_text(s.inv_list_all_tip)
                                    .clicked()
                                {
                                    clicked = Some(BannerClick::ListAll);
                                }
                            }
                        });
                    });
                    match clicked {
                        Some(BannerClick::Extract) => self.extract_archives(),
                        Some(BannerClick::ListAll) => {
                            let archives = self.inventory_tree.start_list_all();
                            self.list_archives(archives);
                        }
                        Some(BannerClick::StopListing) => {
                            if let Err(error) = self.engine.commands.send(Command::StopListing) {
                                self.notice = Some((error.to_string(), true));
                            }
                        }
                        None => {}
                    }
                });
            ui.add_space(8.0);
        }
        if self.moving.is_none() && self.convert && !inventory.others.is_empty() {
            let types = input::extension_counts(&inventory.others, 4);
            self.others_banner(ui, inventory.others.len(), &types, OthersFrom::Inventory);
            ui.add_space(8.0);
        }
        let can_list = !self.busy();
        match inventory_tree::show(
            ui,
            &mut self.inventory_tree,
            self.ui_prefs.language,
            can_list,
        ) {
            Some(inventory_tree::Action::List(archive)) => self.list_archives(vec![archive]),
            Some(inventory_tree::Action::ManagePasswords) => self
                .settings_modal
                .open_tab(settings_modal::SettingsTab::Archives),
            Some(inventory_tree::Action::SetUpTools) => self.open_tools("archive_listing"),
            None => {}
        }
    }

    /// The files a converting batch leaves out, by count and type, with **Move to Archived
    /// originals**, which asks first (`others_prompt`).
    fn others_banner(&mut self, ui: &mut egui::Ui, count: usize, types: &str, from: OthersFrom) {
        let s = i18n::tr(self.ui_prefs.language);
        egui::Frame::new()
            .fill(BLUE.gamma_multiply(0.08))
            .stroke(egui::Stroke::new(1.0_f32, BLUE.gamma_multiply(0.32)))
            .corner_radius(7)
            .inner_margin(egui::Margin::symmetric(12, 9))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(i18n::others_left_out_banner(
                                self.ui_prefs.language,
                                count,
                                types,
                            ))
                            .size(12.5)
                            .strong(),
                        );
                        ui.label(RichText::new(s.inv_others_detail).size(11.5).color(MUTED));
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(
                                !self.archived_originals.trim().is_empty() && !self.busy(),
                                egui::Button::new(RichText::new(s.inv_others_action).size(12.0))
                                    .min_size(Vec2::new(0.0, 28.0)),
                            )
                            .clicked()
                        {
                            self.others_prompt = Some(from);
                        }
                    });
                });
            });
    }

    /// The files the open queue left out (`Session::skipped`, those in Input), when they can
    /// still be moved: a converting queue that is Ready, Finished or Stopped with nothing
    /// running. Planning only reports them in a notice, so this keeps the Move button within
    /// reach once the queue has replaced the Input inventory.
    fn queue_others(&self) -> Option<Vec<PathBuf>> {
        let batch = self.batch.as_ref()?;
        let state = self.shown_state()?;
        let movable = batch.config.convert
            && matches!(
                state,
                BatchState::Ready | BatchState::Finished | BatchState::Stopped
            )
            && self.running_jobs().is_empty();
        let files = movable.then(|| batch.skipped_in_input())?;
        (!files.is_empty()).then_some(files)
    }

    /// The move in progress at the top of the workspace (above the inventory, the queue
    /// overview or the empty state), laid out like a queue row: a MOVE badge, the title and
    /// *7/103 files · 136.2 MB of 914.1 MB · 006.jpg* (the file's path on hover), Stop on the
    /// right, and a bar across the card by bytes (by files while no bytes are counted). Used
    /// for the move to Archived originals and for dropped items moving into Input. Not modal,
    /// so the window stays usable; the engine refuses scans and starts until the move ends.
    fn move_card(&mut self, ui: &mut egui::Ui) {
        let Some(moving) = self.moving.clone() else {
            return;
        };
        let lang = self.ui_prefs.language;
        let s = i18n::tr(lang);
        let counts = i18n::move_progress(
            lang,
            moving.done,
            moving.total,
            moving.bytes_done,
            moving.bytes_total,
        );
        let name = filename(&moving.current);
        let detail = if name.is_empty() {
            counts
        } else {
            format!("{counts} · {name}")
        };
        // Relative to Input, or the full path of a dropped file.
        let path = display_path(&moving.current);
        let stop_tip = if moving.into_input {
            s.move_into_input_stop_tip
        } else {
            s.move_stop_tip
        };
        let mut stop = false;
        card()
            .inner_margin(egui::Margin::symmetric(12, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    badge(ui, s.move_badge, BLUE);
                    // The text column leaves room for Stop, so the two never overlap.
                    let text_width = (ui.available_width() - MOVE_STOP.x - 8.0).max(120.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(text_width, 40.0),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.set_min_width(text_width);
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.add(
                                egui::Label::new(RichText::new(moving.title(s)).strong())
                                    .truncate(),
                            );
                            let label = ui.add(
                                egui::Label::new(RichText::new(&detail).size(12.0).color(MUTED))
                                    .truncate()
                                    .show_tooltip_when_elided(false),
                            );
                            if !path.is_empty() {
                                label.on_hover_text(&path);
                            }
                        },
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let text = if moving.stopping {
                            s.move_stopping
                        } else {
                            s.move_stop
                        };
                        stop = ui
                            .add_enabled(
                                !moving.stopping,
                                egui::Button::new(RichText::new(text).size(12.0))
                                    .min_size(MOVE_STOP),
                            )
                            .on_hover_text(stop_tip)
                            .on_disabled_hover_text(stop_tip)
                            .clicked();
                    });
                });
                ui.add_space(8.0);
                bar_width(ui, ui.available_width(), moving.fraction(), BLUE);
            });
        if stop {
            if let Some(moving) = &mut self.moving {
                moving.stopping = true;
            }
            self.send(Command::StopMove);
        }
    }

    /// Files dragged from Explorer. winit 0.30 reports no cursor position during the drag
    /// (its `IDropTarget` ignores `pt`), so the drop target is the whole window: an overlay
    /// while something hovers, then a choice of what the dropped folder becomes.
    fn receive_drop(&mut self, ctx: &egui::Context) {
        let (hovering, dropped) = ctx.input(|i| {
            (
                !i.raw.hovered_files.is_empty(),
                i.raw
                    .dropped_files
                    .iter()
                    .filter_map(|f| f.path.clone())
                    .collect::<Vec<_>>(),
            )
        });
        let s = i18n::tr(self.ui_prefs.language);
        if hovering {
            let screen = ctx.content_rect();
            egui::Area::new(egui::Id::new("drop_overlay"))
                .order(egui::Order::Foreground)
                .fixed_pos(screen.min)
                .interactable(false)
                .show(ctx, |ui| {
                    ui.painter()
                        .rect_filled(screen, 0.0, BG.gamma_multiply(0.85));
                    ui.painter().rect_stroke(
                        screen.shrink(12.0),
                        10.0,
                        egui::Stroke::new(2.0_f32, BLUE),
                        egui::StrokeKind::Inside,
                    );
                    ui.painter().text(
                        screen.center(),
                        egui::Align2::CENTER_CENTER,
                        s.drop_overlay,
                        egui::FontId::proportional(18.0),
                        TEXT,
                    );
                });
        }
        // One drop at a time: a move waiting for its confirmation keeps its items.
        if dropped.is_empty() || self.drop_move.is_some() {
            return;
        }
        // Read once here, not on every frame of the chooser.
        let dropped: Vec<DroppedItem> = dropped.into_iter().map(DroppedItem::new).collect();
        let one_folder = matches!(dropped.as_slice(), [item] if item.kind == EntryKind::Folder);
        // Files or several items can only move into Input, which needs an Input folder.
        if !one_folder && !self.folders_ready() {
            self.notice = Some((s.drop_needs_input.into(), false));
            return;
        }
        self.dropped = Some(dropped);
    }

    /// What the dropped items are for. One folder: *Use this folder as* Output or Input, or
    /// Move into Input. Files or several items: *Move N items into Input?* with a list of
    /// them (icon, name, the folder they sit in, size). `drop_confirm` follows a move. Moving
    /// waits for a closed queue, the end of another move and an Input folder; the chooser
    /// says which.
    fn drop_prompt(&mut self, ctx: &egui::Context) {
        let Some(items) = self.dropped.clone() else {
            return;
        };
        let lang = self.ui_prefs.language;
        let s = i18n::tr(lang);
        let editable = self.can_edit();
        let one_folder = matches!(items.as_slice(), [item] if item.kind == EntryKind::Folder);
        let input_ready = self.folders_ready();
        let move_locked = if self.moving.is_some() {
            Some(s.drop_move_wait)
        } else if !self.queue_closed() {
            Some(s.drop_queue_open)
        } else if !input_ready {
            Some(s.drop_needs_input)
        } else {
            None
        };
        let modal = dialog(ctx, "dropped_items", |ui| {
            if one_folder {
                dialog_header(ui, s.drop_title, Some(s.drop_folder_subtitle));
                folder_card(ui, &items[0].path);
                if !editable {
                    ui.label(RichText::new(s.paths_locked_note).size(12.0).color(AMBER));
                }
            } else {
                let title = i18n::drop_items_question(lang, items.len());
                dialog_header(ui, &title, Some(s.drop_from_explorer));
                dropped_list(ui, &items, s.drop_kind_folder);
            }
            if let Some(why) = move_locked {
                ui.label(RichText::new(why).size(12.0).color(AMBER));
            }
            let cancel = DialogButton::new(s.inv_others_cancel);
            let move_in = DialogButton::new(s.drop_move_into_input)
                .enabled(editable && input_ready)
                .tips(s.drop_move_tip, move_locked.unwrap_or(s.drop_move_tip));
            if one_folder {
                let buttons = [
                    cancel,
                    DialogButton::new(s.drop_use_output).enabled(editable),
                    move_in,
                    DialogButton::primary(s.drop_use_input).enabled(editable),
                ];
                dialog_buttons(ui, &buttons).map(|i| {
                    [
                        DropChoice::Cancel,
                        DropChoice::Output,
                        DropChoice::Move,
                        DropChoice::Input,
                    ][i]
                })
            } else {
                let buttons = [cancel, move_in.as_primary()];
                dialog_buttons(ui, &buttons).map(|i| [DropChoice::Cancel, DropChoice::Move][i])
            }
        });
        let choice = modal.inner;
        if choice.is_some() || modal.should_close() {
            self.dropped = None;
        }
        match choice {
            Some(DropChoice::Input) => self.input = display_path(&items[0].path),
            Some(DropChoice::Output) => self.output = display_path(&items[0].path),
            Some(DropChoice::Move) => {
                let input = PathBuf::from(self.input.trim());
                let items: Vec<PathBuf> = items.into_iter().map(|item| item.path).collect();
                self.send(Command::InspectDrop {
                    items: items.clone(),
                    input: input.clone(),
                });
                self.drop_move = Some(DropMove {
                    items,
                    input,
                    inspected: None,
                });
            }
            Some(DropChoice::Cancel) | None => {}
        }
    }

    /// The confirmation of *Move into Input*, once the engine has counted the dropped items:
    /// *Move 103 files in 1 folder into Input?*, the size and the Input folder, that the move
    /// cannot be undone, a note when Input is on another drive, and the items that will be
    /// skipped (collapsed).
    fn drop_confirm(&mut self, ctx: &egui::Context) {
        let Some(waiting) = self.drop_move.clone() else {
            return;
        };
        let lang = self.ui_prefs.language;
        let s = i18n::tr(lang);
        let busy = self.busy();
        const SHOWN: usize = 5;
        let modal = dialog(ctx, "drop_move_confirm", |ui| {
            let cancel = DialogButton::new(s.inv_others_cancel);
            let Some(found) = &waiting.inspected else {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new(s.drop_checking).size(15.0).strong());
                });
                ui.label(RichText::new(s.drop_from_explorer).size(12.0).color(MUTED));
                return dialog_buttons(ui, &[cancel]).map(|_| false);
            };
            dialog_header(
                ui,
                &i18n::drop_move_question(lang, found.files, found.folders),
                None,
            );
            let input = display_path(&waiting.input);
            ui.horizontal(|ui| {
                badge(ui, &archive::size(found.bytes), BLUE);
                ui.label(RichText::new("→").color(MUTED));
                ui.label(RichText::new("🗁").size(15.0).color(BLUE));
                ui.add(
                    egui::Label::new(RichText::new(&input).size(12.5))
                        .truncate()
                        .show_tooltip_when_elided(false),
                )
                .on_hover_text(&input);
            });
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                for line in [s.drop_not_copied, s.drop_no_undo, s.drop_nothing_replaced] {
                    ui.label(RichText::new(line).size(12.0).color(MUTED));
                }
            });
            if found.cross_volume {
                note(ui, AMBER, s.drop_cross_volume_title, s.drop_cross_volume);
            }
            let skipped: Vec<(&Path, &str)> = found
                .collisions
                .iter()
                .map(|path| (path.as_path(), s.drop_collision))
                .chain(
                    found
                        .rejected
                        .iter()
                        .map(|(path, why)| (path.as_path(), why.as_str())),
                )
                .collect();
            if !skipped.is_empty() {
                let heading = i18n::drop_skipped(lang, skipped.len());
                egui::CollapsingHeader::new(RichText::new(heading).size(12.0))
                    .id_salt("drop_skipped")
                    .default_open(false)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        for (path, why) in skipped.iter().take(SHOWN) {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!("{} — {why}", filename(path)))
                                        .size(12.0)
                                        .color(MUTED),
                                )
                                .truncate()
                                .show_tooltip_when_elided(false),
                            )
                            .on_hover_text(format!("{}\n{why}", display_path(path)));
                        }
                        if skipped.len() > SHOWN {
                            let more = i18n::and_more(lang, skipped.len() - SHOWN);
                            ui.label(RichText::new(more).size(12.0).color(MUTED));
                        }
                    });
            }
            // An empty dropped folder still moves; nothing to move leaves only Cancel.
            let movable = found.files + found.folders > 0;
            let buttons = [
                cancel,
                DialogButton::primary(s.drop_confirm_move).enabled(movable && !busy),
            ];
            dialog_buttons(ui, &buttons).map(|i| i == 1)
        });
        let choice = modal.inner;
        if choice.is_some() || modal.should_close() {
            self.drop_move = None;
        }
        if choice == Some(true)
            && let Some(found) = waiting.inspected
        {
            self.send(Command::MoveIntoInput {
                request_id: found.request_id,
                items: waiting.items,
                input: waiting.input,
            });
        }
    }

    fn others_prompt(&mut self, ctx: &egui::Context) {
        let Some(from) = self.others_prompt else {
            return;
        };
        let count = match from {
            OthersFrom::Inventory => self.inventory().map(|inventory| inventory.others.len()),
            OthersFrom::Queue => self.queue_others().map(|files| files.len()),
        };
        let Some(count) = count else {
            self.others_prompt = None;
            return;
        };
        let lang = self.ui_prefs.language;
        let s = i18n::tr(lang);
        let archived = self.archived_originals.trim().to_owned();
        let modal = dialog(ctx, "move_other_files", |ui| {
            let question = i18n::others_move_question(lang, count, &archived);
            dialog_header(ui, &question, Some(s.inv_others_detail));
            let buttons = [
                DialogButton::new(s.inv_others_cancel),
                DialogButton::primary(s.inv_others_confirm),
            ];
            dialog_buttons(ui, &buttons).map(|i| i == 1)
        });
        let choice = modal.inner;
        if choice.is_some() || modal.should_close() {
            self.others_prompt = None;
        }
        if choice == Some(true) {
            self.remembered.commit(self.setup(), Instant::now());
            self.send(Command::ArchiveOthers {
                input: self.input.trim().into(),
                archived: archived.into(),
                from_queue: from == OthersFrom::Queue,
            });
        }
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
        let s = i18n::tr(self.ui_prefs.language);
        let ready = self.folders_ready();
        let missing_source =
            !self.input.trim().is_empty() && !Path::new(self.input.trim()).is_dir();
        let height = (ui.available_height() - 20.0).max(180.0);
        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width(), height),
            egui::Layout::top_down(egui::Align::Center),
            |ui| {
                ui.add_space((height * 0.24).clamp(18.0, 90.0));

                // Compact visual pipeline summary: [ input ] -> [ JPG 85% · Preset ] -> [ output ]
                let in_name = filename(Path::new(self.input.trim()));
                let out_name = filename(Path::new(self.output.trim()));
                if self.preset_name.0 != self.preset {
                    self.preset_name = (self.preset.clone(), preset_name(Path::new(&self.preset)));
                }
                let preset_lbl = self
                    .preset_name
                    .1
                    .clone()
                    .unwrap_or_else(|| filename(Path::new(&self.preset)));
                let mode_lbl = if self.convert {
                    format!("JPG {}% · {preset_lbl}", self.quality)
                } else {
                    s.sidebar_copy_only.to_owned()
                };

                let in_txt = if in_name.is_empty() {
                    "…\\input".to_owned()
                } else {
                    format!("…\\{in_name}")
                };
                let out_txt = if out_name.is_empty() {
                    "…\\output".to_owned()
                } else {
                    format!("…\\{out_name}")
                };
                // Measure total width of the 3 pipeline chips + arrows so the row is dead-center.
                let approx_w = (in_txt.len() + mode_lbl.len() + out_txt.len()) as f32 * 6.8 + 115.0;
                ui.horizontal(|ui| {
                    ui.add_space(((ui.available_width() - approx_w) / 2.0).max(0.0));
                    pipeline_chip(ui, &in_txt, BLUE);
                    ui.label(RichText::new("→").color(MUTED));
                    pipeline_chip(ui, &mode_lbl, MUTED);
                    ui.label(RichText::new("→").color(MUTED));
                    pipeline_chip(ui, &out_txt, GREEN);
                });

                ui.add_space(16.0);
                let (title, hint) = if ready {
                    (s.idle_title, s.idle_desc)
                } else if missing_source {
                    (s.missing_source_title, s.missing_source_desc)
                } else {
                    (s.folders_unset_title, s.folders_unset_desc)
                };
                ui.label(RichText::new(title).size(19.0).strong());
                ui.add_space(2.0);
                ui.label(RichText::new(hint).size(13.0).color(if missing_source {
                    AMBER
                } else {
                    MUTED
                }));
                if ready {
                    ui.add_space(16.0);
                    let enabled = self.can_edit() && !self.pending;
                    if ui
                        .add_enabled(
                            enabled,
                            primary(s.scan_input).min_size(Vec2::new(150.0, 38.0)),
                        )
                        .clicked()
                    {
                        self.scan_input();
                    }
                }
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
        // In the overview, not inside a group: the files the queue left out, or their move.
        let overview = self
            .nav
            .current()
            .and_then(|key| self.overview.find(key))
            .is_none();
        if overview && self.moving.is_some() {
            self.move_card(ui);
            ui.add_space(8.0);
        } else if let Some(files) = overview.then(|| self.queue_others()).flatten() {
            let types = input::extension_counts(&files, 4);
            self.others_banner(ui, files.len(), &types, OthersFrom::Queue);
            ui.add_space(8.0);
        }
        let s = i18n::tr(self.ui_prefs.language);
        let live = &self.progress;
        let spinning = self.spinning();
        let Some(batch) = &self.batch else {
            return;
        };
        let overview = &self.overview;
        let activity = &self.activity;
        let filter = self.filter;
        let heading = if batch.extracting {
            s.all_archives
        } else {
            s.all_folders
        };
        let Some(open) = self.nav.current().and_then(|key| overview.find(key)) else {
            let query = self.folder_search.trim().to_lowercase();
            let shown_count = overview
                .groups
                .iter()
                .filter(|g| {
                    g.visible(filter)
                        && (query.is_empty() || g.name.to_lowercase().contains(&query))
                })
                .count();
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(i18n::groups_hint(
                        self.ui_prefs.language,
                        shown_count,
                        batch.extracting,
                    ))
                    .size(12.0)
                    .color(MUTED),
                );
            });
            ui.add_space(4.0);
            let list_height = (ui.available_height() - 28.0).max(120.0);
            let shown = Shown {
                batch,
                overview,
                activity,
                filter,
                query: &query,
                live,
                spinning,
                empty_text: if batch.extracting {
                    s.no_archives_in_view
                } else {
                    s.no_folders_in_view
                },
            };
            if let Some(key) = group_list(ui, &shown, list_height) {
                self.nav.open(key);
            }
            return;
        };
        let group = &overview.groups[open];
        // The header describes the whole group; the tab filters only the list below it.
        let status = activity.status(open, group, batch, Filter::All);
        let active = activity.is_active(open);
        let extracting = group.archive.and_then(|i| live_fraction(batch, live, i));
        let mut back = false;
        // Per-group actions. Retry failed takes the group's failed jobs (its archive included)
        // and, like the action bar's, waits for a paused, finished or ready batch.
        let group_failed = group.counts(Filter::All).failed > 0;
        let retry_allowed = matches!(
            batch.state,
            BatchState::Paused | BatchState::Finished | BatchState::Ready
        );
        let retry_tip = if matches!(status, Status::ArchiveFailed(_)) {
            s.group_retry_archive_tip
        } else {
            s.group_retry_tip
        };
        let output_folder = group.output_folder(batch);
        let mut retry: Option<Vec<uuid::Uuid>> = None;
        let mut open_output = false;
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
            let actions_width = if group_failed { 170.0 } else { 40.0 };
            let name_width = (ui.available_width() - 170.0 - actions_width).max(80.0);
            ui.allocate_ui_with_layout(
                Vec2::new(name_width, 24.0),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.add(
                        egui::Label::new(RichText::new(&group.name).size(15.0).strong()).truncate(),
                    );
                },
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (label, color) = status_chip(status, extracting);
                badge(ui, &label, color);
                spinner(ui, spinning && active);
                if ui
                    .add_enabled(
                        output_folder.is_dir(),
                        egui::Button::new(RichText::new("🗁").size(14.0))
                            .min_size(Vec2::new(28.0, 22.0)),
                    )
                    .on_hover_text(s.group_open_output_tip)
                    .on_disabled_hover_text(s.sidebar_missing_folder_tip)
                    .clicked()
                {
                    open_output = true;
                }
                if group_failed
                    && ui
                        .add_enabled(
                            retry_allowed && !self.busy(),
                            egui::Button::new(s.retry_failed).min_size(Vec2::new(0.0, 22.0)),
                        )
                        .on_hover_text(retry_tip)
                        .on_disabled_hover_text(if retry_allowed {
                            retry_tip
                        } else {
                            s.group_retry_wait_tip
                        })
                        .clicked()
                {
                    retry = Some(
                        group
                            .filtered(batch, Filter::Failed)
                            .map(|i| batch.jobs[i].id)
                            .collect(),
                    );
                }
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
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(RichText::new(s.click_file_hint).size(11.5).color(MUTED));
            });
        });
        if back {
            self.nav.back();
            return;
        }
        if open_output && let Err(error) = open_folder(&output_folder) {
            self.notice = Some((
                format!("Cannot open {}: {error}", display_path(&output_folder)),
                true,
            ));
        }
        if let Some(ids) = retry {
            self.sync_batch_tools();
            self.send(Command::RetryFailedJobs(ids));
            self.vault_hint = None;
            ui.ctx().request_repaint(); // The list is drawn again at once.
            return;
        }
        if shown.is_empty() {
            ui.add_space(30.0);
            ui.label(RichText::new(s.no_files_in_view).color(MUTED));
            ui.add_space(30.0);
            return;
        }
        let has_selected = batch
            .jobs
            .iter()
            .position(|j| Some(j.id) == self.selected)
            .is_some_and(|i| overview.of_job.get(i) == Some(&open));
        let reserved = if has_selected { 118.0 } else { 28.0 };
        let list_height = (ui.available_height() - reserved).max(120.0);
        let row_height = 58.0;
        let mut area = egui::ScrollArea::vertical()
            .id_salt(("job_list", &group.key))
            .scroll_source(MOUSE_SCROLL)
            .max_height(list_height);
        if let Some(id) = self.scroll_to.take()
            && let Some(row) = shown.iter().position(|j| j.id == id)
        {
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
                    .inner_margin(8)
                    .show(ui, |ui| {
                        ui.set_width((ui.available_width() - 2.0).max(0.0));
                        ui.horizontal(|ui| {
                            let (kind, color) = kind_badge(job.kind);
                            badge(ui, kind, color);
                            let name_width = (ui.available_width() - 160.0).max(120.0);
                            ui.allocate_ui_with_layout(
                                Vec2::new(name_width, 38.0),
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
                    self.selected = if self.selected == Some(job.id) {
                        None
                    } else {
                        Some(job.id)
                    };
                }
            }
        });
        ui.add_space(6.0);
        ui.separator();
        // Details only for a file of the open group; another group's selection waits.
        let selected = batch
            .jobs
            .iter()
            .position(|j| Some(j.id) == self.selected)
            .filter(|&i| overview.of_job.get(i) == Some(&open))
            .map(|i| &batch.jobs[i]);
        if let Some(job) = selected {
            let need_pw =
                job.kind == Kind::Archive && job.failure == Some(ArchiveFailure::PasswordRequired);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(s.file_details_heading)
                        .size(11.0)
                        .color(MUTED)
                        .strong(),
                );
                if need_pw {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let btn = egui::Button::new(
                            RichText::new(s.add_password_quick).size(11.5).color(AMBER),
                        )
                        .small();
                        if ui.add(btn).clicked() {
                            self.settings_modal
                                .open_tab(settings_modal::SettingsTab::Archives);
                        }
                    });
                }
            });
            let origin = job
                .archive
                .and_then(|id| batch.jobs.iter().find(|a| a.id == id));
            let (from, to) = match (job.kind, origin) {
                (Kind::Archive, _) => (
                    format!("Archive  {}", display_path(&job.input)),
                    format!("Into       {}", display_path(&job.output)),
                ),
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
                        "Extracted with a vault password (attempt {}) into the temporary workspace.",
                        job.attempts
                    )
                } else {
                    "Extracted into the temporary workspace.".to_owned()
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
                    .max_height(65.0)
                    .show(ui, |ui| {
                        ui.label(RichText::new(error).color(RED).size(12.0));
                    });
            }
        } else {
            ui.label(RichText::new(s.select_file_hint).size(12.0).color(MUTED));
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.receive(ctx);
        self.poll_tools();
        self.sync_window_title(ctx);
        self.sync_keep_awake();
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
            || self.others_prompt.is_some()
            || self.dropped.is_some()
            || self.drop_move.is_some()
            || self.vault_add.is_some()
            || self.vault_remove.is_some()
            || self.tools.open
            || self.tools.prompt.is_some()
            || self.settings_modal.open;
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
        self.others_prompt(ctx);
        self.receive_drop(ctx);
        self.drop_prompt(ctx);
        self.drop_confirm(ctx);
        self.force_stop_prompt(ctx);
        self.vault_prompts(ctx);
        self.tools_prompt(ctx);
        self.tools_window(ctx);
        self.settings_modal_window(ctx);
        self.track_settings(ctx);
    }
    /// Closing normally flushes the settings before the engine stops (`update`); this covers
    /// any other way out.
    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        self.remembered.flush();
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
/// Compact sidebar card spanning full available width.
fn compact_card<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::new()
        .fill(CARD)
        .corner_radius(8)
        .stroke(egui::Stroke::new(1.0_f32, LINE))
        .inner_margin(12)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}
/// Sleek painted horizontal slider (thin 4px track + blue fill + circular thumb).
fn sleek_slider(
    ui: &mut egui::Ui,
    value: &mut u8,
    range: std::ops::RangeInclusive<u8>,
) -> egui::Response {
    let min = f32::from(*range.start());
    let max = f32::from(*range.end()).max(min + 1.0);
    let width = (ui.available_width() - 6.0).max(60.0);
    let (rect, mut response) =
        ui.allocate_exact_size(Vec2::new(width, 20.0), egui::Sense::click_and_drag());

    let pad = 7.0;
    let track_left = rect.left() + pad;
    let track_right = (rect.right() - pad).max(track_left + 1.0);
    let track_w = track_right - track_left;

    if (response.dragged() || response.clicked())
        && let Some(pos) = response.interact_pointer_pos()
    {
        let t = ((pos.x - track_left) / track_w).clamp(0.0, 1.0);
        let new_val = (min + t * (max - min)).round() as u8;
        if new_val != *value {
            *value = new_val;
            response.mark_changed();
        }
    }

    let t = ((f32::from(*value) - min) / (max - min)).clamp(0.0, 1.0);
    let cy = rect.center().y;
    let track_rect = egui::Rect::from_min_max(
        egui::pos2(track_left, cy - 2.0),
        egui::pos2(track_right, cy + 2.0),
    );
    let knob_x = track_left + t * track_w;
    let fill_rect = egui::Rect::from_min_max(
        egui::pos2(track_left, cy - 2.0),
        egui::pos2(knob_x, cy + 2.0),
    );

    let painter = ui.painter();
    painter.rect_filled(track_rect, 2.0, LINE);
    painter.rect_filled(fill_rect, 2.0, BLUE);
    let radius = if response.hovered() || response.dragged() {
        7.5
    } else {
        6.5
    };
    painter.circle(
        egui::pos2(knob_x, cy),
        radius,
        BLUE,
        egui::Stroke::new(2.0_f32, BG),
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}
fn dot_label(
    style: &egui::Style,
    prefix: &str,
    prefix_color: Color32,
    text: &str,
    text_color: Color32,
) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    RichText::new(prefix)
        .size(11.0)
        .color(prefix_color)
        .append_to(
            &mut job,
            style,
            egui::FontSelection::Default,
            egui::Align::Center,
        );
    RichText::new(text).size(12.0).color(text_color).append_to(
        &mut job,
        style,
        egui::FontSelection::Default,
        egui::Align::Center,
    );
    job
}
/// Compact folder path row with tail badge, icon Browse button, and icon Open button.
fn compact_folder_field(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut String,
    accent: Color32,
    browse_tip: &str,
    open_tip: &str,
    missing_tip: &str,
) -> Option<String> {
    let mut error = None;
    let tail = Path::new(value.trim())
        .file_name()
        .map(|name| format!("\\{}", name.to_string_lossy()))
        .unwrap_or_default();
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), 16.0),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.label(RichText::new(label).size(12.0).color(MUTED));
            if !tail.is_empty() {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add(
                        egui::Label::new(RichText::new(tail).size(11.0).color(accent)).truncate(),
                    );
                });
            }
        },
    );
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), 28.0),
        egui::Layout::right_to_left(egui::Align::Center),
        |ui| {
            let folder = Path::new(value.trim());
            let exists = folder.is_dir();
            let open = ui
                .add_enabled(
                    exists,
                    egui::Button::new(RichText::new("↗").size(13.0))
                        .min_size(Vec2::new(28.0, 28.0)),
                )
                .on_hover_text(open_tip)
                .on_disabled_hover_text(missing_tip);
            if open.clicked()
                && let Err(e) = open_folder(folder)
            {
                error = Some(format!("Cannot open {}: {e}", display_path(folder)));
            }
            let browse = tip(
                ui.add(
                    egui::Button::new(RichText::new("🗁").size(13.0))
                        .min_size(Vec2::new(28.0, 28.0)),
                ),
                browse_tip,
            );
            let width = ui.available_width();
            let response = ui.add_sized(
                [width, 28.0],
                egui::TextEdit::singleline(value)
                    .desired_width(width)
                    .vertical_align(egui::Align::Center)
                    .font(egui::FontId::proportional(12.5)),
            );
            if !response.has_focus() && !value.is_empty() {
                response.on_hover_text(value.as_str());
            }
            if browse.clicked() {
                let mut dialog = rfd::FileDialog::new().set_title(label);
                if let Some(directory) = Path::new(value.trim()).ancestors().find(|p| p.is_dir()) {
                    dialog = dialog.set_directory(directory);
                }
                if let Some(path) = dialog.pick_folder() {
                    *value = display_path(&path);
                }
            }
        },
    );
    error
}
/// Compact checkbox row with optional muted right-aligned hint and hover tooltip.
fn option_row(ui: &mut egui::Ui, value: &mut bool, label: &str, hint: Option<&str>, tooltip: &str) {
    ui.horizontal(|ui| {
        tip(check(ui, value, label), tooltip);
        if let Some(hint) = hint {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(RichText::new(hint).size(11.0).color(MUTED));
            });
        }
    });
}
/// Painted pill toggle switch.
fn toggle_switch(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let desired = Vec2::new(34.0, 18.0);
    let (rect, mut response) = ui.allocate_exact_size(desired, egui::Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    let anim = ui.ctx().animate_bool(response.id, *on);
    let bg = Color32::from_rgb(43, 56, 75).lerp_to_gamma(BLUE, anim);
    ui.painter().rect_filled(rect, 9.0, bg);
    let knob_x = egui::lerp(rect.left() + 9.0..=rect.right() - 9.0, anim);
    ui.painter()
        .circle_filled(egui::pos2(knob_x, rect.center().y), 6.5, TEXT);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}
fn pipeline_chip(ui: &mut egui::Ui, text: &str, accent: Color32) {
    egui::Frame::new()
        .fill(PANEL)
        .stroke(egui::Stroke::new(1.0_f32, LINE))
        .corner_radius(7)
        .inner_margin(egui::Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(12.5).color(accent));
        });
}
/// Scan bundled HandBrake JSON presets for dropdown selection.
fn discover_presets(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut presets: Vec<(String, PathBuf)> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|s| s.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
                && !p
                    .file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|n| n.starts_with("archive_passwords"))
        })
        .map(|p| {
            let name = preset_name(&p).unwrap_or_else(|| filename(&p));
            (name, p)
        })
        .collect();
    presets.sort_by_key(|preset| preset.0.to_lowercase());
    presets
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
#[cfg(test)]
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
/// Width of the drop dialogs and the move confirmation, the same for each step so the
/// dialog does not jump in size.
const DIALOG_WIDTH: f32 = 520.0;
/// Every button of a dialog's row: the same height, the primary action included.
const DIALOG_BUTTON: Vec2 = Vec2::new(88.0, 36.0);
/// Stop on the move card.
const MOVE_STOP: Vec2 = Vec2::new(88.0, 32.0);
/// Height of a row in the inventory tree and the dropped items list.
const LIST_ROW: f32 = 26.0;

/// A button of `dialog_buttons`.
#[derive(Clone, Copy)]
struct DialogButton<'a> {
    label: &'a str,
    primary: bool,
    enabled: bool,
    /// Shown on hover while enabled, and while disabled.
    tips: Option<(&'a str, &'a str)>,
}
impl<'a> DialogButton<'a> {
    fn new(label: &'a str) -> Self {
        Self {
            label,
            primary: false,
            enabled: true,
            tips: None,
        }
    }
    fn primary(label: &'a str) -> Self {
        Self::new(label).as_primary()
    }
    fn as_primary(self) -> Self {
        Self {
            primary: true,
            ..self
        }
    }
    fn enabled(self, enabled: bool) -> Self {
        Self { enabled, ..self }
    }
    fn tips(self, enabled: &'a str, disabled: &'a str) -> Self {
        Self {
            tips: Some((enabled, disabled)),
            ..self
        }
    }
}

/// A modal dialog: `card()` at `DIALOG_WIDTH` with 8 px spacing. A click outside or Esc
/// closes it (`ModalResponse::should_close`).
fn dialog<R>(
    ctx: &egui::Context,
    id: &str,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::ModalResponse<R> {
    egui::Modal::new(egui::Id::new(id))
        .frame(card().inner_margin(20))
        .show(ctx, |ui| {
            ui.set_width(DIALOG_WIDTH);
            ui.spacing_mut().item_spacing = Vec2::splat(8.0);
            add(ui)
        })
}

/// A dialog's title (15 pt) and, when given, its muted subtitle (12 pt).
fn dialog_header(ui: &mut egui::Ui, title: &str, subtitle: Option<&str>) {
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 3.0;
        ui.add(egui::Label::new(RichText::new(title).size(15.0).strong()).wrap());
        if let Some(subtitle) = subtitle {
            ui.label(RichText::new(subtitle).size(12.0).color(MUTED));
        }
    });
}

/// A dialog's button row, right-aligned in the order given: Cancel first (leftmost), the
/// primary action last (rightmost). All buttons are `DIALOG_BUTTON` high. Returns the
/// index of the button clicked.
fn dialog_buttons(ui: &mut egui::Ui, buttons: &[DialogButton]) -> Option<usize> {
    ui.add_space(4.0);
    let mut clicked = None;
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), DIALOG_BUTTON.y),
        egui::Layout::right_to_left(egui::Align::Center),
        |ui| {
            for (index, button) in buttons.iter().enumerate().rev() {
                let widget = if button.primary {
                    primary(button.label)
                } else {
                    egui::Button::new(button.label)
                }
                .min_size(DIALOG_BUTTON);
                let mut response = ui.add_enabled(button.enabled, widget);
                if let Some((enabled, disabled)) = button.tips {
                    response = response
                        .on_hover_text(enabled)
                        .on_disabled_hover_text(disabled);
                }
                if response.clicked() {
                    clicked = Some(index);
                }
            }
        },
    );
    clicked
}

/// A framed note in the archive banner's style: a short strong title and one muted line.
fn note(ui: &mut egui::Ui, color: Color32, title: &str, text: &str) {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.08))
        .stroke(egui::Stroke::new(1.0_f32, color.gamma_multiply(0.38)))
        .corner_radius(7)
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.label(
                RichText::new(format!("⚠ {title}"))
                    .size(12.5)
                    .strong()
                    .color(color),
            );
            ui.label(RichText::new(text).size(12.0).color(MUTED));
        });
}

/// The icon of an entry and its colour, as the queue badges colour them (DIR and IMG blue,
/// VID amber, ARC violet). An open folder shows the open folder.
fn kind_icon(kind: EntryKind, open: bool) -> (&'static str, Color32) {
    match kind {
        EntryKind::Folder if open => ("🗁", BLUE),
        EntryKind::Folder => ("🗀", BLUE),
        EntryKind::Image => ("🖼", BLUE),
        EntryKind::Video => ("🎞", AMBER),
        EntryKind::Archive => ("📦", VIOLET),
        EntryKind::Other => ("🗋", MUTED),
    }
}

/// A small badge for list rows, `badge` at row height.
fn tag(ui: &mut egui::Ui, label: &str, color: Color32) {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.13))
        .corner_radius(4)
        .inner_margin(egui::Margin::symmetric(6, 1))
        .show(ui, |ui| {
            ui.add(
                egui::Label::new(RichText::new(label).size(11.0).strong().color(color))
                    .selectable(false),
            );
        });
}

/// A striped row of `LIST_ROW` height across the width, with 10 px side margins. `add`
/// lays it out right to left: the right-aligned detail first, then
/// `ui.with_layout(left_to_right)` for the rest. Labels in it should not be selectable, so
/// a click reaches a `clickable` row (which also highlights on hover).
fn list_row(
    ui: &mut egui::Ui,
    index: usize,
    clickable: bool,
    add: impl FnOnce(&mut egui::Ui),
) -> egui::Response {
    let sense = if clickable {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), LIST_ROW), sense);
    if ui.is_rect_visible(rect) {
        let fill = if clickable && response.hovered() {
            ui.visuals().widgets.hovered.weak_bg_fill
        } else if index.is_multiple_of(2) {
            PANEL
        } else {
            CARD
        };
        ui.painter().rect_filled(rect, 5, fill);
        let mut row = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect.shrink2(Vec2::new(10.0, 0.0)))
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        );
        row.spacing_mut().item_spacing.x = 8.0;
        add(&mut row);
    }
    if clickable {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

/// The folder a path sits in, as shown; empty for a drive root.
fn parent_text(path: &Path) -> String {
    path.parent().map(display_path).unwrap_or_default()
}

/// A dropped folder in the chooser: the folder icon, its name, and the folder it sits in
/// (shortened, the full path on hover).
fn folder_card(ui: &mut egui::Ui, path: &Path) {
    let full = display_path(path);
    egui::Frame::new()
        .fill(INPUT_BG)
        .stroke(egui::Stroke::new(1.0_f32, LINE))
        .corner_radius(7)
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new("🗀").size(22.0).color(BLUE));
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.add(
                        egui::Label::new(RichText::new(filename(path)).size(14.0).strong())
                            .truncate()
                            .show_tooltip_when_elided(false),
                    )
                    .on_hover_text(&full);
                    let parent = parent_text(path);
                    if !parent.is_empty() {
                        ui.add(
                            egui::Label::new(RichText::new(parent).size(12.0).color(MUTED))
                                .truncate()
                                .show_tooltip_when_elided(false),
                        )
                        .on_hover_text(&full);
                    }
                });
            });
        });
}

/// The dropped files and folders, about six rows in view: icon, name, the folder they sit
/// in (shortened, the full path on hover) and on the right a file's size or `folder`.
fn dropped_list(ui: &mut egui::Ui, items: &[DroppedItem], folder: &str) {
    const ROWS: f32 = 6.0;
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(8.0, 2.0);
        egui::ScrollArea::vertical()
            .id_salt("dropped_items_list")
            .scroll_source(MOUSE_SCROLL)
            .auto_shrink([false, true])
            .max_height(ROWS * (LIST_ROW + 2.0) - 2.0)
            .show_rows(ui, LIST_ROW, items.len(), |ui, rows| {
                for row in rows {
                    let item = &items[row];
                    let full = display_path(&item.path);
                    list_row(ui, row, false, |ui| {
                        let size = match (item.kind, item.bytes) {
                            (EntryKind::Folder, _) => folder.to_owned(),
                            (_, Some(bytes)) => archive::size(bytes),
                            (_, None) => String::new(),
                        };
                        ui.add(
                            egui::Label::new(RichText::new(size).size(12.0).color(MUTED))
                                .selectable(false)
                                .wrap_mode(egui::TextWrapMode::Extend),
                        );
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            let (glyph, color) = kind_icon(item.kind, false);
                            ui.add(
                                egui::Label::new(RichText::new(glyph).size(14.0).color(color))
                                    .selectable(false),
                            );
                            ui.add(
                                egui::Label::new(RichText::new(filename(&item.path)).strong())
                                    .selectable(false)
                                    .truncate()
                                    .show_tooltip_when_elided(false),
                            )
                            .on_hover_text(&full);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(parent_text(&item.path))
                                        .size(12.0)
                                        .color(MUTED),
                                )
                                .selectable(false)
                                .truncate()
                                .show_tooltip_when_elided(false),
                            )
                            .on_hover_text(&full);
                        });
                    });
                }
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
    bar_width(ui, 110.0, fraction, color);
}
/// `bar` at another width, such as across the move card.
fn bar_width(ui: &mut egui::Ui, width: f32, fraction: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 6.0), egui::Sense::hover());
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
    query: &'a str,
    live: &'a HashMap<uuid::Uuid, VideoProgress>,
    /// The active row's spinner turns.
    spinning: bool,
    empty_text: &'a str,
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
        query,
        live,
        spinning,
        empty_text,
    } = *shown;
    let rows: Vec<usize> = (0..overview.groups.len())
        .filter(|&i| {
            let g = &overview.groups[i];
            g.visible(filter) && (query.is_empty() || g.name.to_lowercase().contains(query))
        })
        .collect();
    if rows.is_empty() {
        ui.add_space(30.0);
        ui.label(RichText::new(empty_text).color(MUTED));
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
            output_size: None,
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
            output_size: None,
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
            output_size: None,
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
            output_size: None,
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

    #[test]
    fn dynamic_window_titles_format_progress_eta_and_languages() {
        use batch_mover::settings::Language;
        assert_eq!(
            i18n::running_title(69, Some("4m 12s")),
            "69% · ETA 4m 12s — Batch Mover"
        );
        assert_eq!(i18n::running_title(15, None), "15% — Batch Mover");
        assert_eq!(
            i18n::paused_title(Language::En, 42),
            "Paused (42%) — Batch Mover"
        );
        assert_eq!(
            i18n::paused_title(Language::Id, 42),
            "Dijeda (42%) — Batch Mover"
        );
        assert_eq!(
            i18n::finished_title(Language::En, 140, 2),
            "Done (140 ok, 2 failed) — Batch Mover"
        );
        assert_eq!(
            i18n::finished_title(Language::Id, 140, 0),
            "Selesai (140 file) — Batch Mover"
        );
        assert_eq!(
            i18n::archives_found_title(Language::En, 2),
            "Batch Mover — 2 archives found"
        );
        assert_eq!(
            i18n::archives_found_title(Language::Id, 2),
            "Batch Mover — 2 arsip ditemukan"
        );
    }
}
