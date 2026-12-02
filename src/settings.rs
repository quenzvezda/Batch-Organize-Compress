//! Remembered user settings: `settings.json` in the application data folder
//! (`%LOCALAPPDATA%\BatchMover`, see `runtime::discover`). It holds the sidebar choices that
//! seed the next scan, the window geometry and which sidebar sections are open.
//!
//! - The shutdown checkbox is never stored; only its delay is, so a later batch cannot power
//!   the PC off by surprise.
//! - Tool paths, the video preset and the vault are stored only where they differ from what
//!   discovery found (`None` means "use discovery"), so a moved or newly installed tool and
//!   later default locations still apply. A stored path that no longer exists falls back to
//!   discovery with a notice (the vault excepted: it is created on the first added password).
//! - A restored queue keeps its own session settings. [`Remembered`] takes over a sidebar
//!   value only when the user changes it, or all of them when the user scans.
//! - `tools_setup` records that the first-run tool setup was closed (`done`: every tool
//!   works, `skipped`: one was left missing). Absent, the setup screen opens at the next
//!   start, so existing settings files without it show it once.
//! - Saved at most once per [`SAVE_INTERVAL`] while things change, and on close, atomically.
//!   A file that cannot be read or parsed is renamed to `settings.json.bad` (an older `.bad`
//!   is kept, the new one gets a timestamp) and the defaults load.
use crate::model::{Parallel, ShutdownSettings, SoundSettings};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// The file name inside the application data folder.
pub const FILE: &str = "settings.json";
/// The format written. Files with another version load leniently: known fields are read,
/// unknown ones ignored, missing ones take their defaults.
pub const VERSION: u32 = 1;
/// Changes are written at most this often (the first change after a save is written this
/// long after it, together with everything changed meanwhile).
pub const SAVE_INTERVAL: Duration = Duration::from_secs(1);
/// The window size without a remembered one, and the smallest the window can be.
pub const DEFAULT_WINDOW: [f32; 2] = [1280.0, 860.0];
pub const MIN_WINDOW: [f32; 2] = [1000.0, 700.0];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub version: u32,
    pub setup: Setup,
    /// The last normal (not maximized, not minimized) window geometry, and whether the
    /// window was maximized. `None` until the window was first seen.
    pub window: Option<Window>,
    pub sections: Sections,
    pub ui: UiPrefs,
    /// How first-run tool setup was closed; `None` until it was (it opens at start then).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_tools_setup"
    )]
    pub tools_setup: Option<ToolsSetup>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            version: VERSION,
            setup: Setup::default(),
            window: None,
            sections: Sections::default(),
            ui: UiPrefs::default(),
            tools_setup: None,
        }
    }
}

/// Supported display languages. Defaults to English (`En`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    #[default]
    En,
    Id,
}

fn lenient_language<'de, D>(deserializer: D) -> std::result::Result<Language, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

/// Persisted UI preferences for the main layout and Settings dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiPrefs {
    #[serde(deserialize_with = "lenient_language")]
    pub language: Language,
    pub show_title_progress: bool,
    pub confirm_force_stop: bool,
    pub open_output_on_finish: bool,
    /// Hold off Windows sleep while a batch runs (`power::keep_awake`). On by default: the
    /// user who needs it is the one who walks away from a long batch.
    pub keep_awake: bool,
    pub check_updates_on_startup: bool,
    pub sidebar_collapsed: bool,
}
impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            language: Language::En,
            show_title_progress: true,
            confirm_force_stop: true,
            open_output_on_finish: false,
            keep_awake: true,
            check_updates_on_startup: true,
            sidebar_collapsed: false,
        }
    }
}

/// How the first-run tool setup screen was closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolsSetup {
    /// Every tool was found and works.
    Done,
    /// Closed with a tool missing or broken; a scan that needs it asks again.
    Skipped,
}

/// An unknown value (a hand edit, a later version) counts as "not set up yet" instead of
/// making the whole file unreadable.
fn lenient_tools_setup<'de, D>(deserializer: D) -> std::result::Result<Option<ToolsSetup>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

/// The sidebar choices that seed a new scan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Setup {
    /// The last source folder; `None` is the default: `input` in a development checkout,
    /// empty (the user chooses) for an installed copy (`runtime::Locations::input`).
    pub input: Option<PathBuf>,
    /// The last destination folder; `None` is the default, as for `input`.
    pub output: Option<PathBuf>,
    /// Uses a sibling of Input when no custom archive folder is chosen.
    pub archived_originals: Option<PathBuf>,
    pub convert: bool,
    pub auto_extract: bool,
    pub start_after_extract: bool,
    pub quality: u8,
    pub resolution: [u32; 2],
    /// A video preset other than the default one; `None` uses the default.
    pub preset: Option<PathBuf>,
    pub reorganize: bool,
    pub rename: bool,
    pub keep_modified_time: bool,
    pub sound: Sound,
    /// The shutdown delay. The shutdown checkbox itself is never remembered.
    pub shutdown_delay_minutes: u32,
    pub parallel: Parallel,
    /// A password vault other than the default one; `None` uses the default, which is
    /// `archive_passwords.json` in the data folder (before installer-ready paths:
    /// `config\archive_passwords.json` beside the app, copied over once, see `vault::migrate`).
    pub vault: Option<PathBuf>,
    pub tools: Tools,
}
impl Default for Setup {
    fn default() -> Self {
        Self {
            input: None,
            output: None,
            archived_originals: None,
            convert: true,
            // On for a fresh setup, as in the legacy app.
            auto_extract: true,
            start_after_extract: false,
            quality: 85,
            resolution: [2000, 2000],
            preset: None,
            reorganize: false,
            rename: false,
            keep_modified_time: false,
            sound: Sound::default(),
            shutdown_delay_minutes: ShutdownSettings::default().delay_minutes,
            parallel: Parallel::default(),
            vault: None,
            tools: Tools::default(),
        }
    }
}

/// The completion sound, with defaults for missing fields (unlike `SoundSettings` in sessions).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Sound {
    pub enabled: bool,
    pub repeats: u8,
}
impl Default for Sound {
    fn default() -> Self {
        SoundSettings::default().into()
    }
}
impl From<SoundSettings> for Sound {
    fn from(s: SoundSettings) -> Self {
        Self {
            enabled: s.enabled,
            repeats: s.repeats,
        }
    }
}
impl From<Sound> for SoundSettings {
    fn from(s: Sound) -> Self {
        Self {
            enabled: s.enabled,
            repeats: s.repeats,
        }
    }
}

/// Tool paths the user chose instead of the discovered ones. `None` uses discovery.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tools {
    pub handbrake: Option<PathBuf>,
    pub sevenzip: Option<PathBuf>,
}

/// Window geometry. The position is the outer top-left corner in physical pixels, so it can
/// be checked against the monitors before it is used; the size is the inner size in points
/// (DPI independent), as `ViewportBuilder::with_inner_size` takes it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Window {
    pub x: i32,
    pub y: i32,
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
}
impl Default for Window {
    fn default() -> Self {
        Self {
            x: 0,
            y: 0,
            width: DEFAULT_WINDOW[0],
            height: DEFAULT_WINDOW[1],
            maximized: false,
        }
    }
}

/// Which collapsible sidebar sections are open (`true`) rather than collapsed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Sections {
    pub completion_sound: bool,
    pub shutdown: bool,
    pub parallel_images: bool,
    pub archive_passwords: bool,
    pub advanced: bool,
}

impl Settings {
    /// Values moved into the ranges the sidebar allows, for hand-edited files.
    pub fn sanitized(mut self) -> Self {
        let s = &mut self.setup;
        s.quality = s.quality.clamp(1, 100);
        for side in &mut s.resolution {
            *side = (*side).clamp(1, 20000);
        }
        s.sound.repeats = s.sound.repeats.clamp(1, 10);
        s.shutdown_delay_minutes = s.shutdown_delay_minutes.clamp(
            ShutdownSettings::MIN_DELAY_MINUTES,
            ShutdownSettings::MAX_DELAY_MINUTES,
        );
        if let Parallel::Fixed(n) = s.parallel {
            s.parallel = Parallel::Fixed(n.clamp(1, Parallel::MAX_FIXED));
        }
        // Empty paths mean "use the default", as `None` does.
        for path in [
            &mut s.input,
            &mut s.output,
            &mut s.preset,
            &mut s.vault,
            &mut s.tools.handbrake,
            &mut s.tools.sevenzip,
        ] {
            if path.as_ref().is_some_and(|p| p.as_os_str().is_empty()) {
                *path = None;
            }
        }
        if let Some(w) = &mut self.window {
            if !(w.width.is_finite() && w.height.is_finite()) {
                *w = Window {
                    maximized: w.maximized,
                    ..Window::default()
                };
            }
            w.width = w.width.clamp(MIN_WINDOW[0], 20000.0);
            w.height = w.height.clamp(MIN_WINDOW[1], 20000.0);
        }
        self
    }
    /// The inner size to open the window with.
    pub fn window_size(&self) -> [f32; 2] {
        self.window.map_or(DEFAULT_WINDOW, |w| [w.width, w.height])
    }
}

/// Where the paths come from when nothing overrides them: discovery, the data folder (vault)
/// and, in a development checkout, the folders beside it.
#[derive(Debug, Clone)]
pub struct Defaults {
    pub input: PathBuf,
    pub output: PathBuf,
    pub preset: PathBuf,
    pub vault: PathBuf,
    pub handbrake: PathBuf,
    pub sevenzip: PathBuf,
}
impl Defaults {
    pub fn from_locations(l: &crate::runtime::Locations) -> Self {
        Self {
            input: l.input.clone(),
            output: l.output.clone(),
            preset: l.preset.clone(),
            vault: l.vault.clone(),
            handbrake: l.handbrake.clone(),
            sevenzip: l.sevenzip.clone(),
        }
    }
}

/// The paths the sidebar starts with, and the stored overrides that no longer exist.
#[derive(Debug, Clone, PartialEq)]
pub struct Paths {
    pub input: PathBuf,
    pub output: PathBuf,
    pub preset: PathBuf,
    pub vault: PathBuf,
    pub handbrake: PathBuf,
    pub sevenzip: PathBuf,
    /// (label, stored path) of each override that was replaced by the default.
    pub missing: Vec<(&'static str, PathBuf)>,
}
impl Paths {
    /// One line for the notice, or `None` when every stored path was usable.
    pub fn notice(&self) -> Option<String> {
        let parts: Vec<String> = self
            .missing
            .iter()
            .map(|(label, path)| {
                format!(
                    "The saved {label} path {} no longer exists, so the default is used.",
                    path.display()
                )
            })
            .collect();
        (!parts.is_empty()).then(|| parts.join(" "))
    }
}

impl Setup {
    /// The sidebar paths: remembered values, overrides that still exist, else the defaults.
    pub fn resolve(&self, defaults: &Defaults) -> Paths {
        let mut missing = Vec::new();
        let mut pick = |label: &'static str, stored: &Option<PathBuf>, default: &Path| match stored
        {
            Some(path) if usable(path) => path.clone(),
            Some(path) => {
                missing.push((label, path.clone()));
                default.to_path_buf()
            }
            None => default.to_path_buf(),
        };
        let preset = pick("Video preset", &self.preset, &defaults.preset);
        let handbrake = pick("HandBrakeCLI", &self.tools.handbrake, &defaults.handbrake);
        let sevenzip = pick("7-Zip", &self.tools.sevenzip, &defaults.sevenzip);
        Paths {
            input: self.input.clone().unwrap_or_else(|| defaults.input.clone()),
            output: self
                .output
                .clone()
                .unwrap_or_else(|| defaults.output.clone()),
            // Not checked: the vault is created when the first password is added.
            vault: self.vault.clone().unwrap_or_else(|| defaults.vault.clone()),
            preset,
            handbrake,
            sevenzip,
            missing,
        }
    }
}

/// An existing file, or a bare program name (`HandBrakeCLI`) that is looked up on PATH.
fn usable(path: &Path) -> bool {
    path.is_file() || (path.is_relative() && path.components().count() == 1)
}

/// The path as the sidebar field holds it, without surrounding spaces and the `\\?\` prefix
/// that scanned sessions carry, so the same file compares equal either way.
pub fn plain(field: &str) -> PathBuf {
    let field = field.trim();
    if let Some(rest) = field.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    PathBuf::from(field.strip_prefix(r"\\?\").unwrap_or(field))
}

/// A remembered folder: `None` when the field is empty.
pub fn folder(field: &str) -> Option<PathBuf> {
    let path = plain(field);
    (!path.as_os_str().is_empty()).then_some(path)
}

/// An override: `None` when the field is empty or names the default (Windows paths compare
/// without case: `HandbrakeCLI` on disk is discovered as `HandBrakeCLI`).
pub fn override_of(field: &str, default: &Path) -> Option<PathBuf> {
    let path = plain(field);
    let default = plain(&default.to_string_lossy());
    let same = if cfg!(windows) {
        path.to_string_lossy().to_lowercase() == default.to_string_lossy().to_lowercase()
    } else {
        path == default
    };
    (!path.as_os_str().is_empty() && !same).then_some(path)
}

/// Why the stored file was not used.
#[derive(Debug, Clone, PartialEq)]
pub struct Problem {
    /// What is wrong with it.
    pub error: String,
    /// Where the file was moved, or why it could not be moved. While it could not be moved,
    /// nothing is saved, so the file is not overwritten.
    pub moved_to: std::result::Result<PathBuf, String>,
}

#[derive(Debug, Clone)]
pub struct Loaded {
    pub settings: Settings,
    pub path: PathBuf,
    /// The file existed (and was used, unless `problem` is set).
    pub existed: bool,
    /// The version the file declared.
    pub file_version: Option<u32>,
    pub problem: Option<Problem>,
}
impl Loaded {
    /// Whether saving may replace the file.
    pub fn writable(&self) -> bool {
        self.problem.as_ref().is_none_or(|p| p.moved_to.is_ok())
    }
    pub fn notice(&self) -> Option<String> {
        let problem = self.problem.as_ref()?;
        Some(match &problem.moved_to {
            Ok(bad) => format!(
                "Your saved settings could not be read ({}), so the defaults are used. The old file was kept as {}.",
                problem.error,
                bad.display()
            ),
            Err(error) => format!(
                "Your saved settings could not be read ({}), so the defaults are used. The file could not be renamed ({error}), so settings are not saved this time.",
                problem.error
            ),
        })
    }
}

/// Read `path`. A missing file gives the defaults; one that cannot be read or parsed is
/// renamed to `.bad` and gives the defaults with a `problem`.
pub fn load(path: &Path) -> Loaded {
    let mut loaded = Loaded {
        settings: Settings::default(),
        path: path.to_path_buf(),
        existed: false,
        file_version: None,
        problem: None,
    };
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return loaded,
        Err(error) => {
            loaded.existed = true;
            loaded.problem = Some(set_aside(path, format!("cannot read the file: {error}")));
            return loaded;
        }
    };
    loaded.existed = true;
    let parsed = std::str::from_utf8(&bytes)
        .map_err(|_| "not UTF-8 text".to_owned())
        .and_then(|text| {
            // Notepad may add a byte order mark.
            let text = text.strip_prefix('\u{feff}').unwrap_or(text);
            serde_json::from_str::<Settings>(text).map_err(|e| format!("not valid: {e}"))
        });
    match parsed {
        Ok(settings) => {
            loaded.file_version = Some(settings.version);
            loaded.settings = Settings {
                version: VERSION,
                ..settings
            }
            .sanitized();
        }
        Err(error) => loaded.problem = Some(set_aside(path, error)),
    }
    loaded
}

/// Rename an unusable file to `<name>.bad`, or `<name>.<timestamp>.bad` when an older
/// `.bad` exists, so no earlier copy is lost.
fn set_aside(path: &Path, error: String) -> Problem {
    let moved_to = bad_path(path).and_then(|bad| {
        fs::rename(path, &bad)
            .map(|_| bad)
            .map_err(|e| e.to_string())
    });
    Problem { error, moved_to }
}

fn bad_path(path: &Path) -> std::result::Result<PathBuf, String> {
    let name = path
        .file_name()
        .ok_or("the settings path has no file name")?
        .to_string_lossy()
        .into_owned();
    let first = path.with_file_name(format!("{name}.bad"));
    if !first.exists() {
        return Ok(first);
    }
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    for n in 1..1000 {
        let suffix = if n == 1 {
            String::new()
        } else {
            format!("-{n}")
        };
        let candidate = path.with_file_name(format!("{name}.{stamp}{suffix}.bad"));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err("too many .bad files".into())
}

/// Write `settings` to `path` atomically: a flushed temporary file beside it replaces it.
/// Returns the bytes written.
pub fn save(settings: &Settings, path: &Path) -> Result<u64> {
    let folder = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let text = serde_json::to_string_pretty(&Settings {
        version: VERSION,
        ..settings.clone()
    })?;
    let write = || -> std::io::Result<u64> {
        fs::create_dir_all(folder)?;
        let mut temp = tempfile::Builder::new()
            .prefix("settings")
            .suffix(".tmp")
            .tempfile_in(folder)?;
        temp.write_all(text.as_bytes())?;
        temp.flush()?;
        temp.as_file().sync_all()?;
        temp.persist(path).map_err(|e| e.error)?;
        Ok(text.len() as u64)
    };
    write().with_context(|| format!("Cannot save the settings {}", path.display()))
}

/// What a save reports, for the log and a notice.
#[derive(Debug)]
pub struct Saved {
    pub reason: &'static str,
    pub result: Result<u64>,
}

/// The settings as they should be on disk, and when to write them. The GUI reports the
/// sidebar once per frame ([`Self::observe`]); only fields that changed since the previous
/// report are taken over, so a restored queue's values that merely appear in the sidebar
/// ([`Self::resync`]) are not remembered unless the user changes them or scans with them.
#[derive(Debug)]
pub struct Remembered {
    path: PathBuf,
    /// What should be on disk.
    current: Settings,
    /// What is on disk (or was loaded).
    saved: Settings,
    /// The sidebar as last observed.
    seen: Setup,
    due: Option<Instant>,
    interval: Duration,
    writable: bool,
}
impl Remembered {
    /// `seen` is the sidebar as it starts, built from `loaded.settings`.
    pub fn new(loaded: &Loaded, seen: Setup) -> Self {
        Self {
            path: loaded.path.clone(),
            current: loaded.settings.clone(),
            // A file that was set aside is gone, so the defaults are not on disk yet; they
            // are written with the first change, not at once.
            saved: loaded.settings.clone(),
            seen,
            due: None,
            interval: SAVE_INTERVAL,
            writable: loaded.writable(),
        }
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn settings(&self) -> &Settings {
        &self.current
    }
    /// The sidebar after this frame: each field that differs from the last observation was
    /// changed by the user and becomes remembered.
    pub fn observe(&mut self, now: Setup, at: Instant) {
        if now == self.seen {
            return;
        }
        let (before, after, target) = (&self.seen, &now, &mut self.current.setup);
        macro_rules! take {
            ($($field:tt)+) => {
                if after.$($field)+ != before.$($field)+ {
                    target.$($field)+ = after.$($field)+.clone();
                }
            };
        }
        take!(input);
        take!(output);
        take!(archived_originals);
        take!(convert);
        take!(auto_extract);
        take!(start_after_extract);
        take!(quality);
        take!(resolution);
        take!(preset);
        take!(reorganize);
        take!(rename);
        take!(keep_modified_time);
        take!(sound);
        take!(shutdown_delay_minutes);
        take!(parallel);
        take!(vault);
        take!(tools.handbrake);
        take!(tools.sevenzip);
        self.seen = now;
        self.touch(at);
    }
    /// The program replaced the sidebar values (a restored or newly scanned queue): not a
    /// user change, so nothing is taken over.
    pub fn resync(&mut self, now: Setup) {
        self.seen = now;
    }
    /// A scan uses every sidebar value, so all of them become remembered.
    pub fn commit(&mut self, now: Setup, at: Instant) {
        self.current.setup = now.clone();
        self.seen = now;
        self.touch(at);
    }
    pub fn set_window(&mut self, window: Window, at: Instant) {
        if self.current.window != Some(window) {
            self.current.window = Some(window);
            self.touch(at);
        }
    }
    /// Setup was closed: written with the next poll, not after the usual interval.
    pub fn set_tools_setup(&mut self, value: ToolsSetup, at: Instant) {
        if self.current.tools_setup != Some(value) {
            self.current.tools_setup = Some(value);
            self.due = Some(at);
        }
    }
    pub fn set_sections(&mut self, sections: Sections, at: Instant) {
        if self.current.sections != sections {
            self.current.sections = sections;
            self.touch(at);
        }
    }
    pub fn set_ui(&mut self, ui: UiPrefs, at: Instant) {
        if self.current.ui != ui {
            self.current.ui = ui;
            self.touch(at);
        }
    }
    fn touch(&mut self, at: Instant) {
        if self.due.is_none() && self.current != self.saved {
            self.due = Some(at + self.interval);
        }
    }
    /// Write when a change is due. At most one write per interval.
    pub fn poll(&mut self, at: Instant) -> Option<Saved> {
        let due = self.due?;
        if at < due {
            return None;
        }
        self.due = None;
        self.persist("change")
    }
    /// Write any pending change now (application close).
    pub fn flush(&mut self) -> Option<Saved> {
        self.due = None;
        self.persist("close")
    }
    fn persist(&mut self, reason: &'static str) -> Option<Saved> {
        if !self.writable || self.current == self.saved {
            return None;
        }
        let result = save(&self.current, &self.path);
        if result.is_ok() {
            self.saved = self.current.clone();
        }
        Some(Saved { reason, result })
    }
}

/// A rectangle in physical screen pixels: left, top, right, bottom.
pub type ScreenRect = [i32; 4];

/// Whether enough of the window's title bar would be on a monitor's work area to grab it:
/// at least 100 by 16 pixels (or the whole bar when narrower) on one monitor.
pub fn title_bar_visible(title: ScreenRect, work_areas: &[ScreenRect]) -> bool {
    let [left, top, right, bottom] = title;
    let need_w = (right - left).clamp(1, 100);
    let need_h = (bottom - top).clamp(1, 16);
    work_areas.iter().any(|&[l, t, r, b]| {
        let w = right.min(r) - left.max(l);
        let h = bottom.min(b) - top.max(t);
        w >= need_w && h >= need_h
    })
}

/// The remembered outer position, in physical pixels, when its title bar is on a monitor
/// now; `None` (the system places the window) when it is not, e.g. after a monitor was
/// removed, or when the monitors cannot be listed. `scale` is physical pixels per point.
pub fn restorable_position(window: &Window, scale: f32) -> Option<[i32; 2]> {
    let width = (window.width * scale).round() as i32;
    let title = [
        window.x,
        window.y,
        window.x.saturating_add(width),
        window.y.saturating_add((32.0 * scale).round() as i32),
    ];
    let areas = work_areas();
    (!areas.is_empty() && title_bar_visible(title, &areas)).then_some([window.x, window.y])
}

/// The work areas (screen minus taskbar) of all monitors, in physical pixels. Call after the
/// window exists: only a DPI-aware process gets unscaled coordinates.
#[cfg(windows)]
pub fn work_areas() -> Vec<ScreenRect> {
    use windows_sys::Win32::{
        Foundation::{LPARAM, RECT},
        Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO},
    };
    unsafe extern "system" fn collect(
        monitor: HMONITOR,
        _: HDC,
        _: *mut RECT,
        data: LPARAM,
    ) -> windows_sys::core::BOOL {
        // SAFETY: `data` is the `Vec` passed below, alive for the whole enumeration.
        let areas = unsafe { &mut *(data as *mut Vec<ScreenRect>) };
        let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if unsafe { GetMonitorInfoW(monitor, &mut info) } != 0 {
            let r = info.rcWork;
            areas.push([r.left, r.top, r.right, r.bottom]);
        }
        1
    }
    let mut areas: Vec<ScreenRect> = Vec::new();
    // SAFETY: the callback only runs during this call and writes to `areas`.
    unsafe {
        EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(collect),
            &mut areas as *mut Vec<ScreenRect> as LPARAM,
        );
    }
    areas
}
#[cfg(not(windows))]
pub fn work_areas() -> Vec<ScreenRect> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defaults(root: &Path) -> Defaults {
        Defaults {
            input: root.join("input"),
            output: root.join("output"),
            preset: root.join("preset.json"),
            vault: root.join("config").join("archive_passwords.json"),
            handbrake: root.join("found").join("HandBrakeCLI.exe"),
            sevenzip: root.join("found").join("7z.exe"),
        }
    }

    fn every_field_changed(root: &Path) -> Settings {
        Settings {
            version: VERSION,
            setup: Setup {
                input: Some(root.join("photos in")),
                output: Some(root.join("photos out")),
                archived_originals: Some(root.join("processed archives")),
                convert: false,
                auto_extract: false,
                start_after_extract: true,
                quality: 72,
                resolution: [3000, 1500],
                preset: Some(root.join("my preset.json")),
                reorganize: true,
                rename: true,
                keep_modified_time: true,
                sound: Sound {
                    enabled: false,
                    repeats: 4,
                },
                shutdown_delay_minutes: 15,
                parallel: Parallel::Fixed(3),
                vault: Some(root.join("vault.json")),
                tools: Tools {
                    handbrake: Some(root.join("tools").join("HandBrakeCLI.exe")),
                    sevenzip: Some(root.join("tools").join("7z.exe")),
                },
            },
            window: Some(Window {
                x: -1800,
                y: 40,
                width: 1500.0,
                height: 900.0,
                maximized: true,
            }),
            sections: Sections {
                completion_sound: true,
                shutdown: true,
                parallel_images: true,
                archive_passwords: true,
                advanced: true,
            },
            ui: UiPrefs {
                language: Language::Id,
                show_title_progress: false,
                confirm_force_stop: false,
                open_output_on_finish: true,
                keep_awake: false,
                check_updates_on_startup: false,
                sidebar_collapsed: true,
            },
            tools_setup: Some(ToolsSetup::Skipped),
        }
    }

    #[test]
    fn no_file_gives_the_defaults_and_creates_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(FILE);
        let loaded = load(&path);
        assert_eq!(loaded.settings, Settings::default());
        assert!(!loaded.existed && loaded.problem.is_none() && loaded.writable());
        assert!(loaded.notice().is_none());
        let paths = loaded.settings.setup.resolve(&defaults(temp.path()));
        assert_eq!(paths.input, temp.path().join("input"));
        assert_eq!(
            paths.handbrake,
            temp.path().join("found").join("HandBrakeCLI.exe")
        );
        assert!(paths.missing.is_empty());
        // Nothing changed, so nothing is written, also on close.
        let mut remembered = Remembered::new(&loaded, loaded.settings.setup.clone());
        assert!(remembered.flush().is_none());
        assert!(!path.exists());
    }

    #[test]
    fn every_field_round_trips() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(FILE);
        let settings = every_field_changed(temp.path());
        save(&settings, &path).unwrap();
        let loaded = load(&path);
        assert!(loaded.existed && loaded.problem.is_none());
        assert_eq!(loaded.file_version, Some(VERSION));
        assert_eq!(loaded.settings, settings);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"version\": 1"), "{text}");
        // No temporary file is left behind.
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    }

    #[test]
    fn ffprobe_and_ffmpeg_overrides_of_earlier_builds_are_ignored() {
        // Earlier builds restored the recording date with ffprobe and ffmpeg.
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(FILE);
        fs::write(
            &path,
            r#"{"version":1,"setup":{"quality":70,"tools":{"handbrake":"D:/HB/HandBrakeCLI.exe",
                "ffprobe":"D:/ff/ffprobe.exe","ffmpeg":"D:/ff/ffmpeg.exe"}}}"#,
        )
        .unwrap();
        let loaded = load(&path);
        assert!(loaded.problem.is_none());
        assert_eq!(loaded.settings.setup.quality, 70);
        assert_eq!(
            loaded.settings.setup.tools.handbrake,
            Some(PathBuf::from("D:/HB/HandBrakeCLI.exe"))
        );
        save(&loaded.settings, &path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("ffprobe") && !text.contains("ffmpeg"),
            "{text}"
        );
    }

    #[test]
    fn the_tools_setup_flag_is_absent_in_older_files_and_written_once_setup_closes() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(FILE);
        // A file of an earlier build: no flag, so setup opens once.
        fs::write(&path, r#"{"version":1,"setup":{"quality":70}}"#).unwrap();
        let loaded = load(&path);
        assert!(loaded.problem.is_none());
        assert_eq!(loaded.settings.tools_setup, None);
        assert_eq!(loaded.settings.setup.quality, 70);
        // Saving without it does not invent one.
        save(&loaded.settings, &path).unwrap();
        assert!(!fs::read_to_string(&path).unwrap().contains("tools_setup"));
        // Closing setup is written at the next poll, not a second later.
        let mut remembered = Remembered::new(&loaded, loaded.settings.setup.clone());
        let now = Instant::now();
        remembered.set_tools_setup(ToolsSetup::Done, now);
        remembered.poll(now).unwrap().result.unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"tools_setup\": \"done\""), "{text}");
        assert_eq!(load(&path).settings.tools_setup, Some(ToolsSetup::Done));
        assert_eq!(load(&path).settings.setup.quality, 70);
        remembered.set_tools_setup(ToolsSetup::Done, now);
        assert!(remembered.poll(now).is_none(), "unchanged: nothing written");
        // `skipped` reads back; an unknown value means "not set up" and keeps the rest.
        fs::write(&path, r#"{"tools_setup":"skipped"}"#).unwrap();
        assert_eq!(load(&path).settings.tools_setup, Some(ToolsSetup::Skipped));
        fs::write(&path, r#"{"tools_setup":"later","setup":{"rename":true}}"#).unwrap();
        let odd = load(&path);
        assert!(odd.problem.is_none());
        assert_eq!(odd.settings.tools_setup, None);
        assert!(odd.settings.setup.rename);
    }

    #[test]
    fn the_shutdown_checkbox_is_never_stored() {
        let settings = every_field_changed(Path::new("C:\\x"));
        let value = serde_json::to_value(&settings).unwrap();
        let text = value.to_string();
        assert!(!text.contains("\"enabled\":true"), "{text}");
        assert!(value["setup"].get("shutdown").is_none());
        assert_eq!(value["setup"]["shutdown_delay_minutes"], 15);
        // A hand-added shutdown object is ignored.
        let edited: Settings = serde_json::from_str(
            r#"{"setup":{"shutdown":{"enabled":true,"delay_minutes":5},"shutdown_enabled":true}}"#,
        )
        .unwrap();
        assert_eq!(edited.setup.shutdown_delay_minutes, 1);
    }

    #[test]
    fn overrides_apply_only_where_set_and_missing_files_fall_back_with_a_notice() {
        let temp = tempfile::tempdir().unwrap();
        let defaults = defaults(temp.path());
        let tools = temp.path().join("tools");
        fs::create_dir(&tools).unwrap();
        fs::write(tools.join("7z.exe"), b"x").unwrap();
        let setup = Setup {
            tools: Tools {
                handbrake: Some(tools.join("HandBrakeCLI.exe")), // missing
                sevenzip: Some(tools.join("7z.exe")),            // exists
            },
            preset: Some(temp.path().join("gone.json")),
            vault: Some(temp.path().join("new vault.json")), // not created yet: still used
            ..Setup::default()
        };
        let paths = setup.resolve(&defaults);
        assert_eq!(paths.handbrake, defaults.handbrake);
        assert_eq!(paths.sevenzip, tools.join("7z.exe"));
        assert_eq!(paths.preset, defaults.preset);
        assert_eq!(paths.vault, temp.path().join("new vault.json"));
        assert_eq!(
            paths.missing,
            vec![
                ("Video preset", temp.path().join("gone.json")),
                ("HandBrakeCLI", tools.join("HandBrakeCLI.exe")),
            ]
        );
        let notice = paths.notice().unwrap();
        assert!(
            notice.contains("HandBrakeCLI") && notice.contains("gone.json"),
            "{notice}"
        );
        // A program name is looked up on PATH, so it is kept.
        let named = Setup {
            tools: Tools {
                handbrake: None,
                sevenzip: Some("7z".into()),
            },
            ..Setup::default()
        };
        assert_eq!(named.resolve(&defaults).sevenzip, PathBuf::from("7z"));

        // The sidebar stores an override only where it differs from discovery.
        let found = defaults.handbrake.display().to_string();
        assert_eq!(override_of(&found, &defaults.handbrake), None);
        assert_eq!(
            override_of(&format!(r"  \\?\{found} "), &defaults.handbrake),
            None
        );
        assert_eq!(override_of("", &defaults.handbrake), None);
        if cfg!(windows) {
            assert_eq!(
                override_of(&found.to_uppercase(), &defaults.handbrake),
                None
            );
        }
        assert_eq!(
            override_of(r"D:\HB\HandBrakeCLI.exe", &defaults.handbrake),
            Some(PathBuf::from(r"D:\HB\HandBrakeCLI.exe"))
        );
        assert_eq!(
            folder(r"\\?\UNC\server\share\in"),
            Some(PathBuf::from(r"\\server\share\in"))
        );
        assert_eq!(folder("  "), None);
    }

    #[test]
    fn a_corrupt_file_is_set_aside_with_a_notice_and_earlier_bad_files_are_kept() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(FILE);
        fs::write(&path, b"{\"setup\": {\"quality\": ").unwrap();
        let loaded = load(&path);
        assert_eq!(loaded.settings, Settings::default());
        let problem = loaded.problem.clone().unwrap();
        let bad = temp.path().join("settings.json.bad");
        assert_eq!(problem.moved_to, Ok(bad.clone()));
        assert!(!path.exists() && bad.is_file());
        assert!(loaded.writable());
        let notice = loaded.notice().unwrap();
        assert!(
            notice.contains("defaults") && notice.contains("settings.json.bad"),
            "{notice}"
        );

        // A second corrupt file does not replace the first .bad.
        fs::write(&path, b"[1, 2]").unwrap();
        let second = load(&path);
        let moved = second.problem.unwrap().moved_to.unwrap();
        assert_ne!(moved, bad);
        let name = moved.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            name.starts_with("settings.json.") && name.ends_with(".bad"),
            "{name}"
        );
        assert_eq!(fs::read(&bad).unwrap(), b"{\"setup\": {\"quality\": ");
        assert_eq!(fs::read(&moved).unwrap(), b"[1, 2]");

        // Not UTF-8, and a wrong type, are corrupt too.
        fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
        assert!(load(&path).problem.unwrap().error.contains("UTF-8"));
        fs::write(&path, br#"{"setup": {"quality": "high"}}"#).unwrap();
        assert!(load(&path).problem.is_some());
    }

    #[test]
    fn an_unreadable_file_that_cannot_be_moved_is_not_overwritten() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(FILE);
        fs::create_dir(&path).unwrap(); // reading a folder fails
        fs::create_dir(temp.path().join("settings.json.bad")).unwrap();
        let loaded = load(&path);
        let problem = loaded.problem.clone().unwrap();
        // The folder was renamed aside (timestamped, the .bad folder exists).
        assert!(problem.moved_to.is_ok(), "{problem:?}");
        assert!(!path.exists());

        let saving_blocked = Loaded {
            problem: Some(Problem {
                error: "cannot read the file".into(),
                moved_to: Err("in use".into()),
            }),
            ..loaded
        };
        assert!(!saving_blocked.writable());
        assert!(saving_blocked.notice().unwrap().contains("not saved"));
        let mut remembered = Remembered::new(&saving_blocked, Setup::default());
        let start = Instant::now();
        remembered.commit(
            Setup {
                quality: 50,
                ..Setup::default()
            },
            start,
        );
        assert!(remembered.poll(start + SAVE_INTERVAL).is_none());
        assert!(remembered.flush().is_none());
        assert!(!path.exists());
    }

    #[test]
    fn unknown_and_missing_fields_are_tolerated_and_values_are_clamped() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(FILE);
        fs::write(
            &path,
            "\u{feff}{\"version\": 7, \"future\": {\"a\": 1}, \"setup\": {\"quality\": 0, \
             \"resolution\": [0, 99999], \"sound\": {\"repeats\": 50}, \"rename\": true, \
             \"shutdown_delay_minutes\": 0, \"parallel\": {\"Fixed\": 200}, \"input\": \"\", \
             \"later_option\": true}, \"window\": {\"width\": 10}}",
        )
        .unwrap();
        let loaded = load(&path);
        assert!(loaded.problem.is_none());
        assert_eq!(loaded.file_version, Some(7));
        let s = &loaded.settings;
        assert_eq!(s.version, VERSION);
        assert!(s.setup.rename && s.setup.convert && s.setup.auto_extract);
        assert_eq!(s.setup.quality, 1);
        assert_eq!(s.setup.resolution, [1, 20000]);
        assert_eq!(
            s.setup.sound,
            Sound {
                enabled: true,
                repeats: 10
            }
        );
        assert_eq!(s.setup.shutdown_delay_minutes, 1);
        assert_eq!(s.setup.parallel, Parallel::Fixed(Parallel::MAX_FIXED));
        assert_eq!(s.setup.input, None);
        let window = s.window.unwrap();
        assert_eq!(
            [window.width, window.height],
            [MIN_WINDOW[0], DEFAULT_WINDOW[1]]
        );
        assert_eq!(s.sections, Sections::default());
    }

    #[test]
    fn changes_are_written_at_most_once_per_interval() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(FILE);
        let loaded = load(&path);
        let mut remembered = Remembered::new(&loaded, Setup::default());
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut writes = Vec::new();
        // A slider dragged for 2.5 s: a change every 50 ms.
        for step in 0..50u64 {
            let at = ms(step * 50);
            remembered.observe(
                Setup {
                    quality: 50 + step as u8,
                    ..Setup::default()
                },
                at,
            );
            if let Some(saved) = remembered.poll(at) {
                saved.result.unwrap();
                writes.push(step * 50);
            }
        }
        assert_eq!(
            writes,
            vec![1000, 2050],
            "the first change starts the interval"
        );
        for pair in writes.windows(2) {
            assert!(pair[1] - pair[0] >= 1000);
        }
        // The last value is written by the next poll that is due, or on close.
        assert_eq!(load(&path).settings.setup.quality, 50 + 41);
        assert!(remembered.poll(ms(2500)).is_none());
        let closed = remembered.flush().unwrap();
        assert_eq!(closed.reason, "close");
        closed.result.unwrap();
        assert_eq!(load(&path).settings.setup.quality, 50 + 49);
        // Nothing changed since: no further writes.
        assert!(remembered.poll(ms(10_000)).is_none());
        assert!(remembered.flush().is_none());
        // A change that is undone before it is due is not written.
        let before = fs::metadata(&path).unwrap().modified().unwrap();
        remembered.set_sections(
            Sections {
                advanced: true,
                ..Sections::default()
            },
            ms(11_000),
        );
        remembered.set_sections(Sections::default(), ms(11_100));
        assert!(remembered.poll(ms(12_000)).is_none());
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), before);
    }

    #[test]
    fn a_restored_queue_is_not_remembered_until_the_user_changes_something() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(FILE);
        let mine = Settings {
            setup: Setup {
                input: Some(temp.path().join("mine in")),
                output: Some(temp.path().join("mine out")),
                quality: 90,
                parallel: Parallel::Fixed(2),
                ..Setup::default()
            },
            ..Settings::default()
        };
        save(&mine, &path).unwrap();
        let written = fs::read(&path).unwrap();
        let loaded = load(&path);
        let mut remembered = Remembered::new(&loaded, loaded.settings.setup.clone());
        let t0 = Instant::now();
        // The restored queue's settings appear in the sidebar.
        let queue = Setup {
            input: Some(temp.path().join("queue in")),
            output: Some(temp.path().join("queue out")),
            quality: 60,
            rename: true,
            parallel: Parallel::Auto,
            ..Setup::default()
        };
        remembered.resync(queue.clone());
        for n in 0..30 {
            remembered.observe(queue.clone(), t0 + Duration::from_millis(n * 100));
            assert!(
                remembered
                    .poll(t0 + Duration::from_millis(n * 100))
                    .is_none()
            );
        }
        assert!(remembered.flush().is_none());
        assert_eq!(fs::read(&path).unwrap(), written, "settings.json untouched");

        // The user changes Parallel images while the queue exists: only that is taken over.
        let changed = Setup {
            parallel: Parallel::Fixed(6),
            ..queue.clone()
        };
        remembered.observe(changed.clone(), t0 + Duration::from_secs(5));
        remembered.flush().unwrap().result.unwrap();
        let stored = load(&path).settings.setup;
        assert_eq!(stored.parallel, Parallel::Fixed(6));
        assert_eq!(stored.input, mine.setup.input);
        assert_eq!(stored.quality, 90);
        assert!(!stored.rename);

        // Scanning with the sidebar as it is makes every value remembered.
        remembered.commit(changed.clone(), t0 + Duration::from_secs(6));
        remembered.flush().unwrap().result.unwrap();
        assert_eq!(load(&path).settings.setup, changed);
    }

    #[test]
    fn window_positions_off_every_monitor_are_not_restored() {
        let monitors = [[0, 0, 1920, 1040], [1920, 0, 4480, 1400]];
        assert!(title_bar_visible([100, 100, 1380, 132], &monitors));
        // Straddling two monitors still counts.
        assert!(title_bar_visible([1800, 10, 3000, 42], &monitors));
        // The monitor on the left was removed.
        assert!(!title_bar_visible([-1800, 40, -520, 72], &monitors));
        // Only a sliver of the bar shows: not enough to grab it.
        assert!(!title_bar_visible([4440, 100, 5700, 132], &monitors));
        assert!(!title_bar_visible([100, 1035, 1380, 1067], &monitors));
        // Title bar above the top edge.
        assert!(!title_bar_visible([100, -60, 1380, -28], &monitors));
        assert!(!title_bar_visible([100, 100, 1380, 132], &[]));
    }

    #[test]
    fn missing_or_unknown_ui_language_defaults_to_english() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(FILE);
        fs::write(
            &path,
            r#"{"ui":{"language":"fr","show_title_progress":false}}"#,
        )
        .unwrap();
        let loaded = load(&path);
        assert!(loaded.problem.is_none());
        assert_eq!(loaded.settings.ui.language, Language::En);
        assert!(!loaded.settings.ui.show_title_progress);
        assert!(loaded.settings.ui.confirm_force_stop);

        fs::write(&path, r#"{"version":1}"#).unwrap();
        let older = load(&path);
        assert!(older.problem.is_none());
        assert_eq!(older.settings.ui, UiPrefs::default());
    }
}
