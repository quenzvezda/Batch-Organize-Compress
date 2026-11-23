use batch_mover::{
    engine::{Command, Engine, Event},
    model::*,
    runtime::Locations,
    session,
};
use eframe::egui::{self, Color32, RichText, Vec2};
use std::{
    path::{Path, PathBuf},
    time::Duration,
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

pub fn configure(ctx: &egui::Context) {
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
}

pub fn icon() -> egui::IconData {
    let mut rgba = Vec::with_capacity(64 * 64 * 4);
    for y in 0..64 {
        for x in 0..64 {
            let tile = (12..30).contains(&x) || (34..52).contains(&x);
            let row = (12..30).contains(&y) || (34..52).contains(&y);
            let color = if tile && row {
                if x > 32 && y > 32 { GREEN } else { BLUE }
            } else {
                BG
            };
            rgba.extend_from_slice(&color.to_array());
        }
    }
    egui::IconData {
        rgba,
        width: 64,
        height: 64,
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Filter {
    All,
    Images,
    Videos,
    Failed,
}

pub struct App {
    engine: Engine,
    checkpoint: PathBuf,
    batch: Option<Session>,
    input: String,
    output: String,
    python: String,
    handbrake: String,
    preset: String,
    /// Preset path and the `PresetName` read from it, cached so the file is parsed once per change.
    preset_name: (String, Option<String>),
    quality: u8,
    width: u32,
    height: u32,
    flatten: bool,
    rename: bool,
    sound: SoundSettings,
    notice: Option<(String, bool)>,
    pending: bool,
    closing: bool,
    filter: Filter,
    selected: Option<uuid::Uuid>,
    /// Latest encode progress, valid only while that job is still running.
    progress: Option<(uuid::Uuid, VideoProgress)>,
}

impl App {
    pub fn new(locations: Locations) -> Self {
        Self {
            engine: Engine::spawn(locations.checkpoint.clone()),
            checkpoint: locations.checkpoint,
            batch: None,
            input: locations.root.join("input").display().to_string(),
            output: locations.root.join("output").display().to_string(),
            python: locations.python.display().to_string(),
            handbrake: locations.handbrake.display().to_string(),
            preset: locations.preset.display().to_string(),
            preset_name: (String::new(), None),
            quality: 85,
            width: 2000,
            height: 2000,
            flatten: false,
            rename: false,
            sound: SoundSettings::default(),
            notice: None,
            pending: false,
            closing: false,
            filter: Filter::All,
            selected: None,
            progress: None,
        }
    }
    fn send(&mut self, command: Command) {
        match self.engine.commands.send(command) {
            Ok(()) => {
                self.pending = true;
                self.notice = None;
            }
            Err(error) => self.notice = Some((error.to_string(), true)),
        }
    }
    fn config(&self) -> Config {
        Config {
            input: self.input.clone().into(),
            output: self.output.clone().into(),
            python: self.python.clone().into(),
            handbrake: self.handbrake.clone().into(),
            preset: self.preset.clone().into(),
            quality: self.quality,
            resolution: [self.width, self.height],
            reorganize: self.flatten,
            rename: self.rename,
            sound: self.sound,
        }
    }
    fn can_edit(&self) -> bool {
        !self.pending
            && self
                .batch
                .as_ref()
                .is_none_or(|s| matches!(s.state, BatchState::Finished | BatchState::Stopped))
    }
    /// Source exists and a destination is named: the next step is scanning.
    fn folders_ready(&self) -> bool {
        Path::new(self.input.trim()).is_dir() && !self.output.trim().is_empty()
    }
    /// Encode progress for `job`, only while it is the job currently running.
    fn live_progress(&self, job: &Job) -> Option<VideoProgress> {
        self.progress
            .filter(|(id, _)| *id == job.id && job.state == JobState::Running)
            .map(|(_, progress)| progress)
    }
    fn receive(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.engine.events.try_recv() {
            // Progress streams in while a command may still be in flight, so it must not
            // clear `pending` the way command responses do.
            if let Event::Progress { job, progress } = event {
                self.progress = Some((job, progress));
                continue;
            }
            self.pending = false;
            match event {
                Event::Progress { .. } => unreachable!("handled above"),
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
                Event::PlanCancelled => {
                    self.notice = Some(("Scan cancelled. No conversion was started.".into(), false))
                }
                Event::Notice(message) => self.notice = Some((message, false)),
                Event::Snapshot(batch) => {
                    if self.batch.as_ref().is_none_or(|s| s.id != batch.id) {
                        self.input = batch.config.input.display().to_string();
                        self.output = batch.config.output.display().to_string();
                        self.preset = batch.config.preset.display().to_string();
                        self.python = batch.config.python.display().to_string();
                        self.handbrake = batch.config.handbrake.display().to_string();
                        self.quality = batch.config.quality;
                        [self.width, self.height] = batch.config.resolution;
                        self.flatten = batch.config.reorganize;
                        self.rename = batch.config.rename;
                        self.sound = batch.config.sound;
                        self.selected = None;
                        self.filter = Filter::All;
                    }
                    self.batch = Some(batch);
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
            Ok(batch) => self.send(Command::Start(batch)),
            Err(error) => self.notice = Some((format!("{error:#}"), true)),
        }
    }
    fn header(&mut self, ctx: &egui::Context) {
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
                    egui::Frame::new()
                        .fill(Color32::from_rgb(34, 58, 91))
                        .corner_radius(7)
                        .inner_margin(egui::Margin::symmetric(8, 5))
                        .show(ui, |ui| {
                            ui.label(RichText::new("BM").size(15.0).strong().color(BLUE));
                        });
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
                egui::ScrollArea::vertical()
                    .id_salt("setup_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        eyebrow(ui, "BATCH SETUP");
                        ui.add_space(4.0);
                        ui.add_enabled_ui(enabled, |ui| {
                            full_card(ui, |ui| {
                                section(ui, "Folders", "Choose where your media goes.");
                                let errors = [
                                    path_field(
                                        ui,
                                        "Source folder",
                                        &mut self.input,
                                        PathPicker::Folder,
                                    ),
                                    path_field(
                                        ui,
                                        "Destination folder",
                                        &mut self.output,
                                        PathPicker::Folder,
                                    ),
                                ];
                                if let Some(error) = errors.into_iter().flatten().next() {
                                    self.notice = Some((error, true));
                                }
                                ui.label(
                                    RichText::new("Original files stay untouched.")
                                        .size(12.0)
                                        .color(GREEN),
                                );
                            });
                            ui.add_space(4.0);
                            full_card(ui, |ui| {
                                section(ui, "Conversion", "Image and video output settings.");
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
                                    PathPicker::Preset,
                                    self.preset_name.1.clone(),
                                );
                                ui.label(
                                    RichText::new("Images: JPG    |    Videos: MP4")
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
                            });
                            ui.add_space(6.0);
                            // Rarely changed, so it stays collapsed with its state in the title.
                            let sound = if self.sound.enabled {
                                format!("On · {}×", self.sound.repeats)
                            } else {
                                "Off".to_owned()
                            };
                            egui::CollapsingHeader::new(format!("Completion sound · {sound}"))
                                .id_salt("completion_sound")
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
                            egui::CollapsingHeader::new("Advanced · conversion tools").show(
                                ui,
                                |ui| {
                                    path_field(
                                        ui,
                                        "Python executable",
                                        &mut self.python,
                                        PathPicker::Executable,
                                    );
                                    path_field(
                                        ui,
                                        "HandBrakeCLI executable",
                                        &mut self.handbrake,
                                        PathPicker::Executable,
                                    );
                                },
                            );
                        });
                        if !enabled {
                            ui.label(
                                RichText::new(
                                    "Pause and choose Edit setup to change these settings.",
                                )
                                .size(12.0)
                                .color(MUTED),
                            );
                        }
                        // Keep the last card clear of the panel edge when scrolled to the end.
                        ui.add_space(16.0);
                    });
            });
    }
    fn actions(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("actions").frame(egui::Frame::new().fill(PANEL).inner_margin(egui::Margin::symmetric(24,16)))
            .show(ctx, |ui| {
                if let Some((message,error)) = &self.notice {
                    egui::Frame::new().fill(if *error { Color32::from_rgb(62,33,43) } else { CARD }).corner_radius(6).inner_margin(10)
                        .show(ui, |ui| { ui.set_width(ui.available_width()); ui.label(RichText::new(message).color(if *error { RED } else { TEXT })); });
                    ui.add_space(4.0);
                }
                let state = self.batch.as_ref().map(|s| s.state);
                let failed = self.batch.as_ref().map_or(0, Session::failed);
                let (title,hint) = match state {
                    Some(BatchState::Finalizing) => ("Finalizing output", "Publishing converted files and cleaning temporary data."),
                    Some(BatchState::Running) => ("Batch in progress", "Pause finishes the current file before holding the queue."),
                    Some(BatchState::Pausing) => ("Finishing the current file", "The next file will wait until you resume."),
                    Some(BatchState::Paused) => ("Your queue is paused", "Resume from the next pending file, or edit the setup."),
                    Some(BatchState::Ready) => ("Review your queue", "Check the destinations, then start your batch."),
                    Some(BatchState::Finished) => ("Batch finished", "Review the results below. Failed jobs can be retried."),
                    _ if self.folders_ready() => ("Ready to scan", "Scan the source to preview the batch before converting."),
                    _ => ("Ready when you are", "Choose your folders, then scan to preview the batch."),
                };
                let status = match state {
                    Some(state) => batch_label(state).1,
                    None if self.folders_ready() => BLUE,
                    None => MUTED,
                };
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        // Not ui.horizontal: that reserves a full button height for one text line.
                        ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 18.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            let (dot, _) = ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
                            ui.painter().circle_filled(dot.center(), 4.5, status);
                            ui.strong(title);
                        });
                        ui.label(RichText::new(hint).size(12.0).color(MUTED));
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let (label,command,enabled) = if self.can_edit() { ("Scan folders",Command::Plan(self.config()),true) }
                            else { match state {
                                Some(BatchState::Ready) => ("Start batch",Command::Resume,true),
                                Some(BatchState::Paused) => ("Resume batch",Command::Resume,true),
                                Some(BatchState::Running | BatchState::Finalizing) => ("Pause after file",Command::Pause,true),
                                _ => (if self.pending { "Please wait…" } else { "Pausing…" },Command::Pause,false),
                            }};
                        if ui.add_enabled(enabled && !self.pending, primary(label)).clicked() { self.send(command); }
                        if matches!(state,Some(BatchState::Running | BatchState::Pausing))
                            && ui.add_enabled(!self.pending,egui::Button::new(RichText::new("Stop & requeue").color(AMBER))).on_hover_text("Stop the active converter. Its partial file is removed and that job restarts on resume.").clicked() {
                            self.send(Command::StopAndRequeue);
                        }
                        if matches!(state,Some(BatchState::Ready | BatchState::Paused))
                            && ui.add_enabled(!self.pending,egui::Button::new("Edit setup")).clicked() { self.send(Command::CloseQueue); }
                        if failed > 0 && matches!(state,Some(BatchState::Finished | BatchState::Paused))
                            && ui.add_enabled(!self.pending,egui::Button::new("Retry failed")).clicked() { self.send(Command::RetryFailed); }
                        // The setup column is locked while a queue exists, so offer the output
                        // folder here once there is something to look at.
                        if matches!(state, Some(BatchState::Finished | BatchState::Paused))
                            && let Some(output) = self.batch.as_ref().map(|s| s.config.output.clone())
                            && ui.add_enabled(output.is_dir(), egui::Button::new("Open output")).clicked()
                            && let Err(error) = open_folder(&output)
                        {
                            self.notice = Some((format!("Cannot open {}: {error}", output.display()), true));
                        }
                        if self.can_edit() && self.checkpoint.is_file() && ui.button("Restore queue").clicked() { self.restore(); }
                        if self.pending { ui.spinner(); }
                    });
                });
            });
    }
    fn workspace(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(BG).inner_margin(24))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.heading("Conversion queue");
                        ui.label(
                            RichText::new("Every file, destination, and result in one place.")
                                .color(MUTED)
                                .size(13.0),
                        );
                    });
                });
                ui.add_space(12.0);
                let total = self.batch.as_ref().map_or(0, |s| s.jobs.len());
                let completed = self.batch.as_ref().map_or(0, Session::completed);
                let failed = self.batch.as_ref().map_or(0, Session::failed);
                // With nothing scanned the counters are all zero and the tab counts say the
                // same thing, so the summary row only appears once there is a queue.
                if total > 0 {
                    ui.columns(3, |cols| {
                        metric(&mut cols[0], "FILES IN QUEUE", total, BLUE);
                        metric(&mut cols[1], "COMPLETED", completed, GREEN);
                        metric(
                            &mut cols[2],
                            "NEEDS ATTENTION",
                            failed,
                            if failed > 0 { AMBER } else { MUTED },
                        );
                    });
                    ui.add_space(12.0);

                    let staged = self.batch.as_ref().map_or(0, |s| {
                        s.jobs
                            .iter()
                            .filter(|j| j.state == JobState::Staged)
                            .count()
                    });
                    let running = self
                        .batch
                        .as_ref()
                        .and_then(|s| s.jobs.iter().find(|j| j.state == JobState::Running));
                    let live = running.and_then(|job| self.live_progress(job));
                    // Count the running video's encoded fraction so long encodes move the bar.
                    let partial = live.map_or(0.0, |p| p.fraction());
                    let progress = ((completed + failed + staged) as f32 + partial) / total as f32;
                    ui.add(
                        egui::ProgressBar::new(progress)
                            .fill(BLUE)
                            .desired_height(6.0),
                    );
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "{} of {total} processed · {staged} awaiting finalization",
                                completed + failed + staged
                            ))
                            .size(12.0)
                            .color(MUTED),
                        );
                        if let Some(job) = running {
                            let mut text = format!("Now converting: {}", filename(&job.input));
                            if let Some(p) = live {
                                text.push_str(&format!(" · {}", progress_text(&p)));
                            }
                            ui.add(
                                egui::Label::new(RichText::new(text).size(12.0).color(BLUE))
                                    .truncate(),
                            )
                            .on_hover_text(job.input.display().to_string());
                        }
                    });
                    ui.add_space(8.0);
                }
                let count = |kind: Kind| {
                    self.batch
                        .as_ref()
                        .map_or(0, |s| s.jobs.iter().filter(|j| j.kind == kind).count())
                };
                let tabs = [
                    (Filter::All, "All files", total),
                    (Filter::Images, "Images", count(Kind::Image)),
                    (Filter::Videos, "Videos", count(Kind::Video)),
                    (Filter::Failed, "Failed", failed),
                ];
                card().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    // Fill the rest of the panel instead of leaving a dead band below the card.
                    ui.set_min_height(ui.available_height());
                    ui.horizontal(|ui| {
                        for (filter, name, n) in tabs {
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
                        "Scan the source to preview every file before anything converts.",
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
                    if ui.add_enabled(enabled, primary("Scan folders")).clicked() {
                        self.send(Command::Plan(self.config()));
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
    fn queue(&mut self, ui: &mut egui::Ui) {
        let live = self.progress;
        let Some(batch) = &self.batch else {
            return;
        };
        let jobs: Vec<_> = batch
            .jobs
            .iter()
            .filter(|job| match self.filter {
                Filter::All => true,
                Filter::Images => job.kind == Kind::Image,
                Filter::Videos => job.kind == Kind::Video,
                Filter::Failed => matches!(job.state, JobState::Failed(_)),
            })
            .collect();
        if jobs.is_empty() {
            ui.add_space(30.0);
            ui.label(RichText::new("No files in this view.").color(MUTED));
            ui.add_space(30.0);
            return;
        }
        let list_height = (ui.available_height() - 125.0).max(120.0);
        egui::ScrollArea::vertical()
            .id_salt("job_list")
            .max_height(list_height)
            .show_rows(ui, 64.0, jobs.len(), |ui, range| {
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
                                badge(
                                    ui,
                                    if job.kind == Kind::Image {
                                        "IMG"
                                    } else {
                                        "VID"
                                    },
                                    if job.kind == Kind::Image { BLUE } else { AMBER },
                                );
                                let name_width = (ui.available_width() - 120.0).max(120.0);
                                ui.allocate_ui_with_layout(
                                    Vec2::new(name_width, 40.0),
                                    egui::Layout::top_down(egui::Align::Min),
                                    |ui| {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(filename(&job.input)).strong(),
                                            )
                                            .truncate(),
                                        )
                                        .on_hover_text(job.input.display().to_string());
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(format!(
                                                    "to {}",
                                                    filename(&job.output)
                                                ))
                                                .size(12.0)
                                                .color(MUTED),
                                            )
                                            .truncate(),
                                        )
                                        .on_hover_text(job.output.display().to_string());
                                    },
                                );
                                let (label, color) = job_label(&job.state);
                                match live.filter(|(id, _)| {
                                    *id == job.id && job.state == JobState::Running
                                }) {
                                    Some((_, p)) => {
                                        let response = badge(
                                            ui,
                                            &format!("{label} {:.0}%", p.fraction() * 100.0),
                                            color,
                                        );
                                        response.on_hover_text(progress_text(&p));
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
        if let Some(job) = batch.jobs.iter().find(|j| Some(j.id) == self.selected) {
            ui.label(
                RichText::new("FILE DETAILS")
                    .size(11.0)
                    .color(MUTED)
                    .strong(),
            );
            ui.add(egui::Label::new(format!("From  {}", job.input.display())).truncate())
                .on_hover_text(job.input.display().to_string());
            ui.add(egui::Label::new(format!("To       {}", job.output.display())).truncate())
                .on_hover_text(job.output.display().to_string());
            if let JobState::Failed(error) = &job.state {
                egui::ScrollArea::vertical()
                    .id_salt("job_error")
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
        if ctx.input(|i| i.viewport().close_requested()) && !self.closing {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.send(Command::Shutdown);
        }
        ctx.request_repaint_after(Duration::from_millis(100));
        self.header(ctx);
        self.actions(ctx);
        self.settings(ctx);
        self.workspace(ctx);
    }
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
    let mut parts = vec![format!("{:.0}%", p.fraction() * 100.0)];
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
fn duration_text(seconds: u64) -> String {
    match (seconds / 3600, seconds / 60 % 60, seconds % 60) {
        (0, 0, s) => format!("{s}s"),
        (0, m, s) => format!("{m}m {s:02}s"),
        (h, m, _) => format!("{h}h {m:02}m"),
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
    Preset,
    Executable,
}
/// Open a folder in the platform file manager without waiting for it.
fn open_folder(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    let program = "explorer.exe";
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
                    error = Some(format!("Cannot open {}: {e}", folder.display()));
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
                if let Some(directory) = Path::new(value.as_str()).ancestors().find(|p| p.is_dir())
                {
                    dialog = dialog.set_directory(directory);
                }
                let selected = match kind {
                    PathPicker::Folder => dialog.pick_folder(),
                    PathPicker::Preset => {
                        dialog.add_filter("HandBrake preset", &["json"]).pick_file()
                    }
                    PathPicker::Executable => dialog.add_filter("Executable", &["exe"]).pick_file(),
                };
                if let Some(path) = selected {
                    *value = path.display().to_string();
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
fn batch_label(state: BatchState) -> (&'static str, Color32) {
    match state {
        BatchState::Ready => ("Ready to start", BLUE),
        BatchState::Running => ("Converting", BLUE),
        BatchState::Finalizing => ("Finalizing output", BLUE),
        BatchState::Pausing => ("Pausing after this file", AMBER),
        BatchState::Paused => ("Paused", AMBER),
        BatchState::Finished => ("Batch finished", GREEN),
        BatchState::Stopped => ("Ready to set up", MUTED),
    }
}
fn job_label(state: &JobState) -> (&'static str, Color32) {
    match state {
        JobState::Pending => ("Pending", MUTED),
        JobState::Running => ("Converting", BLUE),
        JobState::Staged => ("Converted", BLUE),
        JobState::Completed => ("Completed", GREEN),
        JobState::Failed(_) => ("Failed", RED),
    }
}
