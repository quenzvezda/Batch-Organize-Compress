//! First-run tool setup and the question a scan asks when a tool it needs is missing.
//!
//! - The setup window has a row per tool with its status (`tools::Status`), version, path and
//!   where it was found. HandBrakeCLI offers Download (the pinned release, `download`),
//!   Locate… and Skip; 7-Zip, bundled with the installer, offers Locate…. Continue records
//!   `settings.json`'s `tools_setup` (`done` when both work, else `skipped`). It opens at start
//!   while `tools_setup` is absent, and from Advanced (Set up tools…) or the action bar.
//! - The scan question (`Event::ToolsRequired`) names what needs the tool ("3 videos need
//!   HandBrakeCLI") and offers Download (HandBrakeCLI), Locate…, Continue without them and
//!   Cancel. Download or Locate… answers `ToolAnswer::Retry` with the new path; the engine
//!   checks it and asks again when it still fails.
//! - The tool checks and the download run off the UI thread; the window only polls them.
use super::{
    AMBER, App, BG, BLUE, Color32, GREEN, MUTED, RED, RichText, TEXT, Vec2, badge, card, egui,
    primary,
};
use batch_mover::{
    archive,
    download::{self, Message, Outcome, Update},
    engine::{Command, ToolAnswer, ToolNeed},
    model::BatchState,
    settings::{self, ToolsSetup},
    tools::{self, Status, Tool},
};
use std::{
    path::{Path, PathBuf},
    sync::mpsc,
    time::Instant,
};

/// The setup window, the scan question and the download they share.
#[derive(Default)]
pub(super) struct ToolsView {
    pub open: bool,
    /// The status of each tool (`Tool::ALL` order); `None` while it is being checked.
    pub status: [Option<Status>; 2],
    checks: Option<mpsc::Receiver<(Tool, Status)>>,
    /// The HandBrakeCLI row was skipped in this window.
    pub skipped: bool,
    pub download: Option<DownloadView>,
    /// The result of the last download or Locate…, shown under the rows.
    pub hint: Option<(String, bool)>,
    /// The open scan question.
    pub prompt: Option<Prompt>,
}

pub(super) struct DownloadView {
    running: download::Running,
    pub stage: Stage,
    /// The quarters of the download already logged (`tool_download_progress`).
    logged: u64,
    received: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Stage {
    Connecting,
    Receiving {
        received: u64,
        total: u64,
        bytes_per_second: f64,
    },
    Retrying(String),
    Verifying,
    Extracting,
}

pub(super) struct Prompt {
    pub request_id: uuid::Uuid,
    pub needs: Vec<ToolNeed>,
}

fn index(tool: Tool) -> usize {
    match tool {
        Tool::HandBrake => 0,
        Tool::SevenZip => 1,
    }
}

/// What the scan question says: its title, the Continue button and what Continue does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PromptText {
    pub title: String,
    pub continue_label: &'static str,
    pub continue_hint: String,
}

pub(super) fn prompt_text(needs: &[ToolNeed]) -> PromptText {
    let need = |n: &ToolNeed| {
        let verb = if n.files == 1 { "needs" } else { "need" };
        format!("{} {verb} {}", n.tool.files(n.files), n.tool.name())
    };
    let title = match needs {
        [one] => need(one),
        _ => needs.iter().map(need).collect::<Vec<_>>().join(" and "),
    };
    let has = |tool| needs.iter().any(|n| n.tool == tool);
    let (continue_label, what) = match (has(Tool::HandBrake), has(Tool::SevenZip)) {
        (true, false) => ("Continue without videos", "The videos"),
        (false, true) => ("Continue without archives", "The archives"),
        _ => ("Continue without them", "They"),
    };
    PromptText {
        title,
        continue_label,
        continue_hint: format!(
            "{what} are listed as failed (\"not set up\"); everything else is planned. Once the tool is set up, Retry failed takes them."
        ),
    }
}

/// The buttons of a tool's row in the setup window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RowAction {
    Download,
    Locate,
    Skip,
}

/// HandBrakeCLI that is not working can be downloaded, located or skipped; one that works can
/// still be replaced by another file. 7-Zip comes with the installer, so it is only located.
/// Nothing while it is checked or downloaded.
pub(super) fn row_actions(tool: Tool, status: Option<&Status>, busy: bool) -> Vec<RowAction> {
    let Some(status) = status else {
        return Vec::new();
    };
    if busy && tool == Tool::HandBrake {
        return Vec::new();
    }
    match (tool, status.is_found()) {
        (Tool::HandBrake, false) => vec![RowAction::Download, RowAction::Locate, RowAction::Skip],
        (Tool::HandBrake, true) | (Tool::SevenZip, false) => vec![RowAction::Locate],
        (Tool::SevenZip, true) => Vec::new(),
    }
}

/// How the window was closed, for `settings.json`.
pub(super) fn closed_as(status: &[Option<Status>; 2]) -> ToolsSetup {
    if status
        .iter()
        .all(|s| s.as_ref().is_some_and(Status::is_found))
    {
        ToolsSetup::Done
    } else {
        ToolsSetup::Skipped
    }
}

fn download_label() -> String {
    format!(
        "Download v{} ({})",
        tools::HANDBRAKE.version,
        archive::size(tools::HANDBRAKE.size)
    )
}

fn stage_text(stage: &Stage) -> (String, Option<f32>) {
    match stage {
        Stage::Connecting => ("Connecting to GitHub…".into(), None),
        Stage::Receiving {
            received,
            total,
            bytes_per_second,
        } => (
            format!(
                "{} of {} · {}/s",
                archive::size(*received),
                archive::size(*total),
                archive::size(*bytes_per_second as u64)
            ),
            Some(*received as f32 / (*total).max(1) as f32),
        ),
        Stage::Retrying(error) => (format!("Connection lost, trying again… ({error})"), None),
        Stage::Verifying => ("Checking the SHA-256…".into(), Some(1.0)),
        Stage::Extracting => ("Installing…".into(), Some(1.0)),
    }
}

impl App {
    /// Open the setup window and check both tools again.
    pub(super) fn open_tools(&mut self, reason: &'static str) {
        if !self.tools.open {
            self.tools.open = true;
            self.tools.skipped = false;
            self.log(
                "INFO",
                "tools_setup_opened",
                serde_json::json!({"reason": reason}),
            );
        }
        self.rediscover();
        self.check_tools();
    }
    /// Look for the tools again (file existence only, in the folders found at startup): a
    /// download or an install since then becomes the default, and a field that held the
    /// default (or a bare name, as a queue scanned without the tool records it) takes it.
    /// A loaded queue takes the new paths too.
    fn rediscover(&mut self) {
        let mut changed = false;
        for tool in Tool::ALL {
            let found = tools::discovered_path(tool, &self.search);
            let (field, default) = match tool {
                Tool::HandBrake => (&mut self.handbrake, &mut self.defaults.handbrake),
                Tool::SevenZip => (&mut self.sevenzip, &mut self.defaults.sevenzip),
            };
            let plain = settings::plain(field);
            let follows_default =
                settings::override_of(field, default).is_none() || tools::is_bare(&plain);
            *default = found.clone();
            if follows_default && settings::override_of(field, &found).is_some() {
                *field = found.display().to_string();
                changed = true;
            }
        }
        if changed {
            self.push_tools_to_batch();
        }
    }
    /// Send the sidebar's tool paths to a loaded queue that uses others.
    fn push_tools_to_batch(&mut self) {
        let Some(batch) = &self.batch else {
            return;
        };
        let (handbrake, sevenzip) = (
            settings::plain(&self.handbrake),
            settings::plain(&self.sevenzip),
        );
        if batch.config.handbrake != handbrake || batch.config.sevenzip != sevenzip {
            self.send(Command::SetTools {
                handbrake,
                sevenzip,
            });
        }
    }
    /// The status of the tools in the fields, on a thread (HandBrakeCLI `--version` takes
    /// about a second).
    pub(super) fn check_tools(&mut self) {
        let (send, receive) = mpsc::channel();
        let search = self.search.clone();
        let paths = [
            (Tool::HandBrake, settings::plain(&self.handbrake)),
            (Tool::SevenZip, settings::plain(&self.sevenzip)),
        ];
        self.tools.status = [None, None];
        self.tools.checks = Some(receive);
        std::thread::spawn(move || {
            for (tool, path) in paths {
                let status = tools::status(tool, &path, &search, tools::check);
                if send.send((tool, status)).is_err() {
                    return;
                }
            }
        });
    }
    /// Collect finished checks and download progress. Called every frame.
    pub(super) fn poll_tools(&mut self) {
        if let Some(checks) = &self.tools.checks {
            let results: Vec<_> = checks.try_iter().collect();
            for (tool, status) in results {
                self.log(
                    if status.is_found() { "INFO" } else { "WARN" },
                    "tool_status",
                    serde_json::json!({
                        "tool": tool, "status": status.key(), "path": status.path(),
                        "version": match &status { Status::Found { version, .. } => Some(version), _ => None },
                        "source": match &status {
                            Status::Found { source, .. } | Status::Broken { source, .. } => Some(source.key()),
                            Status::Missing => None,
                        },
                        "error": match &status { Status::Broken { error, .. } => Some(error), _ => None },
                    }),
                );
                self.tools.status[index(tool)] = Some(status);
            }
        }
        let Some(view) = &mut self.tools.download else {
            return;
        };
        let messages: Vec<Message> = view.running.messages.try_iter().collect();
        for message in messages {
            match message {
                Message::Update(update) => self.download_update(update),
                Message::Done(outcome) => self.download_done(outcome),
            }
        }
    }
    fn download_update(&mut self, update: Update) {
        let Some(view) = &mut self.tools.download else {
            return;
        };
        let mut record = None;
        match update {
            Update::Started { url, from, total } => {
                view.stage = Stage::Connecting;
                record = Some((
                    "INFO",
                    "tool_download_started",
                    serde_json::json!({"tool":"handbrake","version":tools::HANDBRAKE.version,"url":url,"from":from,"total":total}),
                ));
            }
            Update::Progress {
                received,
                total,
                bytes_per_second,
            } => {
                view.stage = Stage::Receiving {
                    received,
                    total,
                    bytes_per_second,
                };
                view.received = received;
                // Sparse: once per quarter.
                let quarter = received.saturating_mul(4) / total.max(1);
                if quarter > view.logged && quarter < 4 {
                    view.logged = quarter;
                    record = Some((
                        "INFO",
                        "tool_download_progress",
                        serde_json::json!({"received":received,"total":total,"bytes_per_second":bytes_per_second.round()}),
                    ));
                }
            }
            Update::Retrying {
                attempt,
                from,
                error,
            } => {
                view.stage = Stage::Retrying(error.clone());
                record = Some((
                    "WARN",
                    "tool_download_retry",
                    serde_json::json!({"attempt":attempt,"from":from,"error":error}),
                ));
            }
            Update::Downloaded { bytes, seconds } => {
                record = Some((
                    "INFO",
                    "tool_download_finished",
                    serde_json::json!({"bytes":bytes,"seconds":(seconds*10.0).round()/10.0}),
                ));
            }
            Update::Verifying => view.stage = Stage::Verifying,
            Update::Extracting => view.stage = Stage::Extracting,
        }
        if let Some((level, event, data)) = record {
            self.log(level, event, data);
        }
    }
    fn download_done(&mut self, outcome: Outcome) {
        let received = self.tools.download.take().map_or(0, |v| v.received);
        match outcome {
            Outcome::Installed { path, version } => {
                self.log(
                    "INFO",
                    "tool_installed",
                    serde_json::json!({"tool":"handbrake","version":version,"path":path}),
                );
                // Discovery finds the download first from now on, so the field is no override.
                self.defaults.handbrake = tools::discovered_path(Tool::HandBrake, &self.search);
                self.tools.hint = Some((format!("HandBrakeCLI {version} was installed."), false));
                self.use_tool(Tool::HandBrake, path);
                if !self.tools.open && self.tools.prompt.is_none() {
                    self.notice = Some((format!("HandBrakeCLI {version} was installed."), false));
                }
            }
            Outcome::Cancelled => {
                self.log(
                    "INFO",
                    "tool_download_cancelled",
                    serde_json::json!({"received":received}),
                );
                self.tools.hint = Some((
                    "Download cancelled. Download again continues where it stopped.".into(),
                    false,
                ));
            }
            Outcome::Failed(failure) => {
                let data = match &failure {
                    download::Failure::HashMismatch { expected, actual } => {
                        serde_json::json!({"expected":expected,"actual":actual,"url":tools::HANDBRAKE.url})
                    }
                    _ => serde_json::json!({"error":failure.message(),"received":received}),
                };
                self.log("ERROR", failure.event(), data);
                self.tools.hint = Some((failure.message(), true));
                if !self.tools.open && self.tools.prompt.is_none() {
                    self.notice = Some((failure.message(), true));
                }
            }
        }
    }
    pub(super) fn start_download(&mut self, ctx: &egui::Context) {
        if self.tools.download.is_some() {
            return;
        }
        let ctx = ctx.clone();
        let running = download::spawn(
            tools::HANDBRAKE,
            self.data.clone(),
            download::Options::default(),
            download::check_handbrake,
            move || ctx.request_repaint(),
        );
        self.tools.hint = None;
        self.tools.skipped = false;
        self.tools.download = Some(DownloadView {
            running,
            stage: Stage::Connecting,
            logged: 0,
            received: 0,
        });
    }
    /// A file picker for the tool's executable.
    fn locate(&self, tool: Tool) -> Option<PathBuf> {
        let current = settings::plain(match tool {
            Tool::HandBrake => &self.handbrake,
            Tool::SevenZip => &self.sevenzip,
        });
        let mut dialog = rfd::FileDialog::new()
            .set_title(format!("Locate {}", tool.executable()))
            .add_filter(tool.name(), &["exe"]);
        if let Some(folder) = current.ancestors().skip(1).find(|p| p.is_dir()) {
            dialog = dialog.set_directory(folder);
        }
        dialog.pick_file()
    }
    /// Use `path` for `tool`: the sidebar field (stored as an override only when it differs
    /// from discovery), the loaded batch (`Command::SetTools`, so Retry failed uses it), and a
    /// fresh check of the rows.
    pub(super) fn use_tool(&mut self, tool: Tool, path: PathBuf) {
        let text = path.display().to_string();
        match tool {
            Tool::HandBrake => self.handbrake = text,
            Tool::SevenZip => self.sevenzip = text,
        }
        self.log(
            "INFO",
            "tool_chosen",
            serde_json::json!({"tool":tool,"path":path,"source":tools::source_of(tool, &path, &self.search).key()}),
        );
        self.push_tools_to_batch();
        // Answering a scan question with the new path checks it in the engine.
        if let Some(prompt) = self.tools.prompt.take() {
            self.send(Command::AnswerTools {
                request_id: prompt.request_id,
                answer: ToolAnswer::Retry {
                    handbrake: settings::plain(&self.handbrake),
                    sevenzip: settings::plain(&self.sevenzip),
                },
            });
        }
        if self.tools.open {
            self.check_tools();
        }
    }
    pub(super) fn close_tools(&mut self) {
        let result = closed_as(&self.tools.status);
        self.tools.open = false;
        self.remembered.set_tools_setup(result, Instant::now());
        let status: Vec<_> = self
            .tools
            .status
            .iter()
            .map(|s| s.as_ref().map_or("checking", Status::key))
            .collect();
        self.log(
            "INFO",
            "tools_setup_closed",
            serde_json::json!({"result": result, "handbrake": status[0], "sevenzip": status[1],
                "skipped": self.tools.skipped, "downloading": self.tools.download.is_some()}),
        );
    }
    fn log(&self, level: &'static str, event: &'static str, data: serde_json::Value) {
        let _ = self
            .engine
            .commands
            .send(Command::Log { level, event, data });
    }
    /// The progress of a running download with its Cancel button.
    fn download_row(&mut self, ui: &mut egui::Ui) {
        let Some(view) = &self.tools.download else {
            return;
        };
        let cancelling = view.running.cancelled();
        let (text, fraction) = stage_text(&view.stage);
        let fraction = fraction.unwrap_or(0.0);
        ui.add_space(4.0);
        let (rect, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 6.0), egui::Sense::hover());
        ui.painter().rect_filled(rect, 3, BG);
        if fraction > 0.0 {
            let mut fill = rect;
            fill.set_width((rect.width() * fraction.clamp(0.0, 1.0)).max(rect.height()));
            ui.painter().rect_filled(fill, 3, BLUE);
        }
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(if cancelling {
                    "Cancelling…".to_owned()
                } else {
                    text
                })
                .size(12.0)
                .color(MUTED),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let cancel = matches!(
                    view.stage,
                    Stage::Connecting | Stage::Receiving { .. } | Stage::Retrying(_)
                );
                if ui
                    .add_enabled(cancel && !cancelling, egui::Button::new("Cancel"))
                    .clicked()
                    && let Some(view) = &self.tools.download
                {
                    view.running.cancel();
                }
            });
        });
    }
    fn tool_row(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, tool: Tool) {
        let status = self.tools.status[index(tool)].clone();
        let busy = self.tools.download.is_some();
        card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(tool.name()).size(15.0).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (label, color) = match &status {
                        _ if tool == Tool::HandBrake && busy => ("Downloading", BLUE),
                        None => ("Checking…", MUTED),
                        Some(Status::Found { .. }) => ("Ready", GREEN),
                        Some(Status::Missing) if tool == Tool::HandBrake && self.tools.skipped => {
                            ("Skipped", MUTED)
                        }
                        Some(Status::Missing) => ("Not found", AMBER),
                        Some(Status::Broken { .. }) => ("Not working", RED),
                    };
                    badge(ui, label, color);
                });
            });
            ui.label(RichText::new(tool.purpose()).size(12.0).color(MUTED));
            match &status {
                Some(Status::Found {
                    path,
                    version,
                    source,
                }) => {
                    ui.label(
                        RichText::new(format!("Version {version} · {}", source.label()))
                            .size(13.0)
                            .color(TEXT),
                    );
                    path_line(ui, path);
                }
                Some(Status::Broken {
                    path,
                    source,
                    error,
                }) => {
                    ui.label(
                        RichText::new(format!("{} · {error}", source.label()))
                            .size(12.0)
                            .color(RED),
                    );
                    path_line(ui, path);
                }
                Some(Status::Missing) if !(tool == Tool::HandBrake && busy) => {
                    let text = match tool {
                        Tool::HandBrake if self.tools.skipped => {
                            "Skipped. A scan with videos asks again."
                        }
                        Tool::HandBrake => {
                            "Not found on this PC. Download the official release from GitHub (checked with its SHA-256), or locate HandBrakeCLI.exe."
                        }
                        Tool::SevenZip => {
                            "Not found. The installer brings it in bin\\; otherwise install 7-Zip or locate 7z.exe."
                        }
                    };
                    ui.label(RichText::new(text).size(12.0).color(MUTED));
                }
                _ => {}
            }
            if tool == Tool::HandBrake {
                self.download_row(ui);
            }
            let actions = row_actions(tool, status.as_ref(), busy);
            if !actions.is_empty() {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    for action in actions {
                        let clicked = match action {
                            RowAction::Download => ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(download_label())
                                            .strong()
                                            .color(Color32::from_rgb(12, 26, 46)),
                                    )
                                    .fill(BLUE)
                                    .corner_radius(6)
                                    .min_size(Vec2::new(0.0, 30.0)),
                                )
                                .on_hover_text(tools::HANDBRAKE.url)
                                .clicked(),
                            RowAction::Locate => ui
                                .add(egui::Button::new("Locate…").min_size(Vec2::new(0.0, 30.0)))
                                .clicked(),
                            RowAction::Skip => ui
                                .add_enabled(
                                    !self.tools.skipped,
                                    egui::Button::new("Skip").min_size(Vec2::new(0.0, 30.0)),
                                )
                                .on_hover_text("Images work without it. A scan with videos asks again.")
                                .clicked(),
                        };
                        if clicked {
                            match action {
                                RowAction::Download => self.start_download(ctx),
                                RowAction::Locate => {
                                    if let Some(path) = self.locate(tool) {
                                        self.tools.hint = None;
                                        self.use_tool(tool, path);
                                    }
                                }
                                RowAction::Skip => self.tools.skipped = true,
                            }
                        }
                    }
                });
            }
        });
    }
    /// The setup window.
    pub(super) fn tools_window(&mut self, ctx: &egui::Context) {
        if !self.tools.open {
            return;
        }
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::new("tools_setup"))
            .frame(card().inner_margin(20))
            .show(ctx, |ui| {
                ui.set_width(540.0);
                ui.label(RichText::new("Set up conversion tools").size(18.0).strong());
                ui.label(
                    RichText::new(
                        "Images convert without any tool. Videos need HandBrakeCLI; archives (Auto-extract) need 7-Zip.",
                    )
                    .size(13.0)
                    .color(MUTED),
                );
                ui.add_space(8.0);
                for tool in Tool::ALL {
                    self.tool_row(ui, ctx, tool);
                    ui.add_space(6.0);
                }
                if let Some((text, error)) = &self.tools.hint {
                    ui.label(
                        RichText::new(text)
                            .size(12.0)
                            .color(if *error { RED } else { GREEN }),
                    );
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Open again under Advanced · conversion tools.")
                            .size(12.0)
                            .color(MUTED),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let checking = self.tools.status.iter().any(Option::is_none);
                        let mut button = ui
                            .add_enabled(!checking, primary("Continue"))
                            .on_disabled_hover_text("Checking the tools…");
                        if self.tools.download.is_some() {
                            button = button.on_hover_text("The download goes on in the background.");
                        }
                        if button.clicked() {
                            close = true;
                        }
                    });
                });
            });
        // Escape or a click outside closes like Continue, once the checks are done.
        if (close || modal.should_close()) && self.tools.status.iter().all(Option::is_some) {
            self.close_tools();
        }
    }
    /// The scan question.
    pub(super) fn tools_prompt(&mut self, ctx: &egui::Context) {
        let Some(prompt) = &self.tools.prompt else {
            return;
        };
        let needs = prompt.needs.clone();
        let request_id = prompt.request_id;
        let text = prompt_text(&needs);
        let mut answer = None;
        let mut locate = None;
        let mut download = false;
        let busy = self.tools.download.is_some();
        let modal = egui::Modal::new(egui::Id::new("tools_prompt"))
            .frame(card().inner_margin(20))
            .show(ctx, |ui| {
                ui.set_width(500.0);
                ui.label(RichText::new(&text.title).size(16.0).strong());
                for need in &needs {
                    ui.add_space(6.0);
                    card().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new(need.tool.name()).strong());
                        ui.label(RichText::new(need.tool.purpose()).size(12.0).color(MUTED));
                        ui.label(RichText::new(&need.error).size(12.0).color(RED));
                        if need.tool == Tool::HandBrake {
                            self.download_row(ui);
                        }
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if need.tool == Tool::HandBrake
                                && ui
                                    .add_enabled(
                                        !busy,
                                        egui::Button::new(
                                            RichText::new(download_label())
                                                .strong()
                                                .color(Color32::from_rgb(12, 26, 46)),
                                        )
                                        .fill(BLUE)
                                        .corner_radius(6)
                                        .min_size(Vec2::new(0.0, 30.0)),
                                    )
                                    .on_hover_text(tools::HANDBRAKE.url)
                                    .clicked()
                            {
                                download = true;
                            }
                            if ui
                                .add_enabled(
                                    !(busy && need.tool == Tool::HandBrake),
                                    egui::Button::new("Locate…").min_size(Vec2::new(0.0, 30.0)),
                                )
                                .clicked()
                            {
                                locate = Some(need.tool);
                            }
                        });
                    });
                }
                if let Some((hint, true)) = &self.tools.hint {
                    ui.label(RichText::new(hint).size(12.0).color(RED));
                }
                ui.add_space(6.0);
                ui.label(RichText::new(&text.continue_hint).size(12.0).color(MUTED));
                ui.add_space(8.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(!busy, primary(text.continue_label))
                        .clicked()
                    {
                        answer = Some(ToolAnswer::Continue);
                    }
                    if ui
                        .add(egui::Button::new("Cancel").min_size(Vec2::new(90.0, 42.0)))
                        .clicked()
                    {
                        answer = Some(ToolAnswer::Cancel);
                    }
                });
            });
        if answer.is_none() && modal.should_close() {
            answer = Some(ToolAnswer::Cancel);
        }
        if download {
            self.start_download(ctx);
        }
        if let Some(tool) = locate
            && let Some(path) = self.locate(tool)
        {
            self.tools.hint = None;
            self.use_tool(tool, path); // Answers the question with the new path.
            return;
        }
        if let Some(answer) = answer {
            if matches!(answer, ToolAnswer::Cancel)
                && let Some(view) = &self.tools.download
            {
                view.running.cancel();
            }
            self.tools.prompt = None;
            self.tools.hint = None;
            self.send(Command::AnswerTools { request_id, answer });
        }
    }
    /// Jobs planned or started without their tool, for the action bar's Set up tools button.
    pub(super) fn not_set_up(&self) -> usize {
        self.batch.as_ref().map_or(0, |s| {
            s.jobs
                .iter()
                .filter(|j| {
                    matches!(&j.state, batch_mover::model::JobState::Failed(reason)
                        if reason == batch_mover::engine::HANDBRAKE_NOT_SET_UP
                            || reason == batch_mover::engine::SEVENZIP_NOT_SET_UP)
                })
                .count()
        })
    }
    /// Before Retry failed: a batch scanned with other tool paths than the sidebar's now (the
    /// user changed Advanced after it finished) takes the sidebar's.
    pub(super) fn sync_batch_tools(&mut self) {
        if self.batch.as_ref().is_some_and(|b| {
            matches!(
                b.state,
                BatchState::Finished | BatchState::Paused | BatchState::Ready
            )
        }) {
            self.push_tools_to_batch();
        }
    }
}

/// A tool's path in small text. A long one keeps its end (version folder and file name)
/// and loses its start.
fn path_line(ui: &mut egui::Ui, path: &Path) {
    let text = path.display().to_string();
    // About 5.8 points per character at this size.
    let fits = (ui.available_width() / 5.8) as usize;
    ui.add(egui::Label::new(
        RichText::new(elide_start(&text, fits))
            .size(11.0)
            .color(MUTED),
    ))
    .on_hover_text(text);
}

/// `text` shortened to `max` characters by replacing its start with `…`.
fn elide_start(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max || max < 2 {
        return text.to_owned();
    }
    let tail: String = text.chars().skip(count - (max - 1)).collect();
    format!("…{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn need(tool: Tool, files: usize) -> ToolNeed {
        ToolNeed {
            tool,
            files,
            path: tool.program().into(),
            error: "fixture".into(),
        }
    }
    fn found() -> Status {
        Status::Found {
            path: "C:/x.exe".into(),
            version: "1".into(),
            source: tools::Source::System,
        }
    }

    #[test]
    fn the_scan_question_names_what_needs_which_tool_and_what_continue_does() {
        let videos = prompt_text(&[need(Tool::HandBrake, 3)]);
        assert_eq!(videos.title, "3 videos need HandBrakeCLI");
        assert_eq!(videos.continue_label, "Continue without videos");
        assert!(videos.continue_hint.contains("Retry failed"));
        let one = prompt_text(&[need(Tool::HandBrake, 1)]);
        assert_eq!(one.title, "1 video needs HandBrakeCLI");
        let archives = prompt_text(&[need(Tool::SevenZip, 2)]);
        assert_eq!(archives.title, "2 archives need 7-Zip");
        assert_eq!(archives.continue_label, "Continue without archives");
        let both = prompt_text(&[need(Tool::HandBrake, 1), need(Tool::SevenZip, 1)]);
        assert_eq!(
            both.title,
            "1 video needs HandBrakeCLI and 1 archive needs 7-Zip"
        );
        assert_eq!(both.continue_label, "Continue without them");
    }

    #[test]
    fn rows_offer_download_only_for_a_handbrake_that_does_not_work() {
        use RowAction::*;
        let missing = Status::Missing;
        let broken = Status::Broken {
            path: "C:/x.exe".into(),
            source: tools::Source::Override,
            error: "crashed".into(),
        };
        assert_eq!(
            row_actions(Tool::HandBrake, Some(&missing), false),
            [Download, Locate, Skip]
        );
        assert_eq!(
            row_actions(Tool::HandBrake, Some(&broken), false),
            [Download, Locate, Skip]
        );
        assert_eq!(
            row_actions(Tool::HandBrake, Some(&found()), false),
            [Locate]
        );
        assert!(row_actions(Tool::HandBrake, Some(&missing), true).is_empty());
        assert!(row_actions(Tool::HandBrake, None, false).is_empty());
        // 7-Zip is bundled: located when missing, nothing when it works, also mid-download.
        assert_eq!(row_actions(Tool::SevenZip, Some(&missing), true), [Locate]);
        assert!(row_actions(Tool::SevenZip, Some(&found()), false).is_empty());
    }

    #[test]
    fn setup_is_done_only_when_both_tools_work() {
        assert_eq!(closed_as(&[Some(found()), Some(found())]), ToolsSetup::Done);
        assert_eq!(
            closed_as(&[Some(Status::Missing), Some(found())]),
            ToolsSetup::Skipped
        );
        assert_eq!(closed_as(&[Some(found()), None]), ToolsSetup::Skipped);
    }

    #[test]
    fn download_progress_reads_as_sizes_and_speed() {
        let (text, fraction) = stage_text(&Stage::Receiving {
            received: 12_300_000,
            total: 25_721_458,
            bytes_per_second: 4_200_000.0,
        });
        assert_eq!(text, "12.3 MB of 25.7 MB · 4.2 MB/s");
        assert!((fraction.unwrap() - 0.478).abs() < 0.01);
        assert_eq!(download_label(), "Download v1.11.2 (25.7 MB)");
    }

    #[test]
    fn long_paths_keep_their_end() {
        assert_eq!(elide_start("C:/a/b.exe", 20), "C:/a/b.exe");
        assert_eq!(
            elide_start("C:/long/folder/1.11.2/HandBrakeCLI.exe", 24),
            "…1.11.2/HandBrakeCLI.exe"
        );
    }
}
