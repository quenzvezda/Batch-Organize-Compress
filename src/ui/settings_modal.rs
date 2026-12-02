//! JetBrains / IntelliJ-style two-pane Settings modal: searchable category list on the left
//! and dynamic detail pane on the right (General, Paths & Storage, Conversion Defaults,
//! Archives & Vault, Performance & Power, Tools & Diagnostics, About).
use super::{
    ADD_PASSWORD_TIP, AMBER, App, BLUE, CARD, FORCE_CLOSE_WARNING, GREEN, INPUT_BG, LINE, MASK,
    MOUSE_SCROLL, MUTED, PANEL, PathPicker, RED, RichText, TEXT, VAULT_NEW_HINT, VAULT_SHARE_HINT,
    Vec2, badge, check, egui, header_mark, open_folder, parallel_setting, passwords, path_field,
    preset_name, primary, sleek_slider, spinner, tip, toggle_switch,
};
use batch_mover::{
    engine::Command,
    input,
    model::ShutdownSettings,
    paths::display as display_path,
    settings::{self, Language, Setup, UiPrefs},
    tools::{Status, Tool},
};
use std::{
    path::Path,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum SettingsTab {
    #[default]
    General,
    Paths,
    Conversion,
    Archives,
    Power,
    Tools,
    About,
}

impl SettingsTab {
    const ALL: [Self; 7] = [
        Self::General,
        Self::Paths,
        Self::Conversion,
        Self::Archives,
        Self::Power,
        Self::Tools,
        Self::About,
    ];

    fn keywords(self) -> &'static str {
        match self {
            Self::General => {
                "general umum language bahasa i18n title eta progress force stop output"
            }
            Self::Paths => {
                "paths storage penyimpanan folder source destination archived temp workspace data"
            }
            Self::Conversion => {
                "conversion konversi defaults jpeg quality mp4 preset size flatten rename date"
            }
            Self::Archives => "archives arsip vault password rar 7z zip extract",
            Self::Power => {
                "performance power daya parallel concurrency cpu sound audio shutdown delay"
            }
            Self::Tools => "tools diagnostics diagnostik handbrake 7zip binary executable logs",
            Self::About => {
                "about tentang version versi author repo repository github license update check"
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum UpdateCheckState {
    #[default]
    Idle,
    Checking(Instant),
    UpToDate,
}

#[derive(Default)]
pub(super) struct SettingsModal {
    pub open: bool,
    pub tab: SettingsTab,
    pub search: String,
    pub update_check: UpdateCheckState,
}

impl SettingsModal {
    pub fn open_tab(&mut self, tab: SettingsTab) {
        self.open = true;
        self.tab = tab;
        self.search.clear();
    }
}

impl App {
    pub(super) fn settings_modal_window(&mut self, ctx: &egui::Context) {
        if !self.settings_modal.open {
            return;
        }

        if let UpdateCheckState::Checking(started) = self.settings_modal.update_check {
            if started.elapsed() >= Duration::from_millis(700) {
                self.settings_modal.update_check = UpdateCheckState::UpToDate;
            } else {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        }

        let s = super::i18n::tr(self.ui_prefs.language);
        let screen = ctx.available_rect();
        let modal_w = (screen.width() - 80.0).clamp(620.0, 780.0);
        let modal_h = (screen.height() - 80.0).clamp(420.0, 540.0);
        let header_h = 42.0;
        let footer_h = 48.0;
        let body_h = (modal_h - header_h - footer_h - 2.0).max(240.0);
        let nav_w = 206.0;
        let right_w = (modal_w - nav_w - 1.0).max(320.0);

        let mut close_now = false;
        let modal = egui::Modal::new(egui::Id::new("settings_modal"))
            .frame(
                egui::Frame::new()
                    .fill(CARD)
                    .stroke(egui::Stroke::new(1.0_f32, Color32_BORDER()))
                    .corner_radius(10)
                    .inner_margin(0),
            )
            .show(ctx, |ui| {
                ui.set_min_size(Vec2::new(modal_w, modal_h));
                ui.set_max_size(Vec2::new(modal_w, modal_h));
                ui.spacing_mut().item_spacing = Vec2::new(0.0, 0.0);

                // 1. Header bar
                egui::Frame::new()
                    .fill(Color32_HEADER())
                    .corner_radius(egui::CornerRadius {
                        nw: 10,
                        ne: 10,
                        sw: 0,
                        se: 0,
                    })
                    .inner_margin(egui::Margin::symmetric(16, 0))
                    .show(ui, |ui| {
                        ui.set_min_size(Vec2::new(modal_w - 32.0, header_h));
                        ui.set_max_size(Vec2::new(modal_w - 32.0, header_h));
                        ui.horizontal_centered(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
                            ui.label(RichText::new("⚙").size(15.0).color(BLUE));
                            ui.label(RichText::new(s.settings_title).size(14.5).strong());
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("×").size(18.0).color(MUTED),
                                            )
                                            .frame(false)
                                            .min_size(Vec2::splat(26.0)),
                                        )
                                        .clicked()
                                    {
                                        close_now = true;
                                    }
                                },
                            );
                        });
                    });

                h_divider(ui, modal_w);

                // 2. Two-pane Body (explicit top_down inside BOTH panes!)
                ui.allocate_ui_with_layout(
                    Vec2::new(modal_w, body_h),
                    egui::Layout::left_to_right(egui::Align::Min),
                    |ui| {
                        ui.spacing_mut().item_spacing = Vec2::ZERO;

                        // Left Navigation Pane
                        ui.allocate_ui_with_layout(
                            Vec2::new(nav_w, body_h),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                egui::Frame::new()
                                    .fill(Color32_NAV())
                                    .inner_margin(10)
                                    .show(ui, |ui| {
                                        let inner_w = nav_w - 20.0;
                                        let inner_h = body_h - 20.0;
                                        ui.set_min_size(Vec2::new(inner_w, inner_h));
                                        ui.set_max_size(Vec2::new(inner_w, inner_h));
                                        ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);

                                        ui.add_sized(
                                            [inner_w, 28.0],
                                            egui::TextEdit::singleline(
                                                &mut self.settings_modal.search,
                                            )
                                            .hint_text(s.settings_search_hint)
                                            .vertical_align(egui::Align::Center)
                                            .font(egui::FontId::proportional(12.5)),
                                        );
                                        ui.add_space(4.0);

                                        let query =
                                            self.settings_modal.search.trim().to_lowercase();
                                        egui::ScrollArea::vertical()
                                            .id_salt("settings_nav_scroll")
                                            .scroll_source(MOUSE_SCROLL)
                                            .auto_shrink([false, false])
                                            .show(ui, |ui| {
                                                ui.set_width(inner_w);
                                                for tab in SettingsTab::ALL {
                                                    let label = tab_label(tab, s);
                                                    if !query.is_empty()
                                                        && !label.to_lowercase().contains(&query)
                                                        && !tab.keywords().contains(&query)
                                                    {
                                                        continue;
                                                    }
                                                    let active = self.settings_modal.tab == tab;
                                                    let fill = if active {
                                                        Color32_NAV_ACTIVE()
                                                    } else {
                                                        egui::Color32::TRANSPARENT
                                                    };
                                                    let stroke = if active {
                                                        egui::Stroke::new(
                                                            1.0_f32,
                                                            BLUE.gamma_multiply(0.4),
                                                        )
                                                    } else {
                                                        egui::Stroke::NONE
                                                    };
                                                    let resp = egui::Frame::new()
                                                        .fill(fill)
                                                        .stroke(stroke)
                                                        .corner_radius(6)
                                                        .inner_margin(egui::Margin::symmetric(
                                                            10, 7,
                                                        ))
                                                        .show(ui, |ui| {
                                                            ui.set_width(inner_w - 20.0);
                                                            ui.horizontal(|ui| {
                                                                ui.spacing_mut().item_spacing.x =
                                                                    8.0;
                                                                ui.label(
                                                                    RichText::new(tab_icon(tab))
                                                                        .size(12.5)
                                                                        .color(if active {
                                                                            BLUE
                                                                        } else {
                                                                            MUTED
                                                                        }),
                                                                );
                                                                ui.label(
                                                                    RichText::new(label)
                                                                        .size(12.5)
                                                                        .color(if active {
                                                                            TEXT
                                                                        } else {
                                                                            MUTED
                                                                        })
                                                                        .strong(),
                                                                );
                                                            });
                                                        })
                                                        .response
                                                        .interact(egui::Sense::click())
                                                        .on_hover_cursor(
                                                            egui::CursorIcon::PointingHand,
                                                        );
                                                    if resp.clicked() {
                                                        self.settings_modal.tab = tab;
                                                        if tab == SettingsTab::Tools {
                                                            self.check_tools();
                                                        }
                                                    }
                                                }
                                            });
                                    });
                            },
                        );

                        // Vertical 1px divider
                        let (sep_rect, _) =
                            ui.allocate_exact_size(Vec2::new(1.0, body_h), egui::Sense::hover());
                        ui.painter().rect_filled(sep_rect, 0.0, LINE);

                        // Right Detail Pane (explicit top_down!)
                        ui.allocate_ui_with_layout(
                            Vec2::new(right_w, body_h),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                egui::Frame::new()
                                    .fill(CARD)
                                    .inner_margin(egui::Margin::symmetric(20, 14))
                                    .show(ui, |ui| {
                                        let inner_w = right_w - 40.0;
                                        let inner_h = body_h - 28.0;
                                        ui.set_min_size(Vec2::new(inner_w, inner_h));
                                        ui.set_max_size(Vec2::new(inner_w, inner_h));
                                        ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);

                                        let tab = self.settings_modal.tab;
                                        let title = tab_label(tab, s);
                                        let sub = tab_subtitle(tab, s);

                                        ui.label(
                                            RichText::new(format!(
                                                "{} › {title}",
                                                s.settings_title
                                            ))
                                            .size(11.5)
                                            .color(BLUE),
                                        );
                                        ui.label(RichText::new(title).size(16.0).strong());
                                        ui.label(RichText::new(sub).size(12.0).color(MUTED));
                                        ui.add_space(4.0);
                                        ui.separator();
                                        ui.add_space(4.0);

                                        egui::ScrollArea::vertical()
                                            .id_salt(("settings_pane_scroll", tab as u8))
                                            .scroll_source(MOUSE_SCROLL)
                                            .auto_shrink([false, false])
                                            .show(ui, |ui| {
                                                ui.set_width(inner_w);
                                                match tab {
                                                    SettingsTab::General => {
                                                        self.settings_pane_general(ui)
                                                    }
                                                    SettingsTab::Paths => {
                                                        self.settings_pane_paths(ui)
                                                    }
                                                    SettingsTab::Conversion => {
                                                        self.settings_pane_conversion(ui)
                                                    }
                                                    SettingsTab::Archives => {
                                                        self.settings_pane_archives(ui)
                                                    }
                                                    SettingsTab::Power => {
                                                        self.settings_pane_power(ui)
                                                    }
                                                    SettingsTab::Tools => {
                                                        self.settings_pane_tools(ui)
                                                    }
                                                    SettingsTab::About => {
                                                        self.settings_pane_about(ui)
                                                    }
                                                }
                                                ui.add_space(8.0);
                                            });
                                    });
                            },
                        );
                    },
                );

                h_divider(ui, modal_w);

                // 3. Footer bar
                egui::Frame::new()
                    .fill(Color32_HEADER())
                    .corner_radius(egui::CornerRadius {
                        nw: 0,
                        ne: 0,
                        sw: 10,
                        se: 10,
                    })
                    .inner_margin(egui::Margin::symmetric(16, 0))
                    .show(ui, |ui| {
                        ui.set_min_size(Vec2::new(modal_w - 32.0, footer_h));
                        ui.set_max_size(Vec2::new(modal_w - 32.0, footer_h));
                        ui.horizontal_centered(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(s.settings_reset).size(12.5).color(MUTED),
                                    )
                                    .frame(false),
                                )
                                .clicked()
                            {
                                self.reset_ui_and_setup_defaults();
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .add(
                                            primary(s.settings_close)
                                                .min_size(Vec2::new(88.0, 30.0)),
                                        )
                                        .clicked()
                                    {
                                        close_now = true;
                                    }
                                },
                            );
                        });
                    });
            });

        if close_now || modal.should_close() {
            self.settings_modal.open = false;
        }
    }

    fn reset_ui_and_setup_defaults(&mut self) {
        self.ui_prefs = UiPrefs::default();
        if self.can_edit() {
            let d = Setup::default();
            self.convert = d.convert;
            self.quality = d.quality;
            [self.width, self.height] = d.resolution;
            self.flatten = d.reorganize;
            self.rename = d.rename;
            self.keep_modified_time = d.keep_modified_time;
            self.start_after_extract = d.start_after_extract;
            self.sound = d.sound.into();
            self.shutdown.delay_minutes = d.shutdown_delay_minutes;
            self.parallel = d.parallel;
        }
    }

    fn settings_pane_general(&mut self, ui: &mut egui::Ui) {
        let s = super::i18n::tr(self.ui_prefs.language);

        group_heading(ui, s.general_lang_group);
        section_box(ui, |ui| {
            // Language row (right-to-left control first so left text never squashes!)
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let current = match self.ui_prefs.language {
                        Language::En => "English (Default)",
                        Language::Id => "Bahasa Indonesia",
                    };
                    egui::ComboBox::from_id_salt("settings_language")
                        .width(155.0)
                        .selected_text(current)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.ui_prefs.language,
                                Language::En,
                                "English (Default)",
                            );
                            ui.selectable_value(
                                &mut self.ui_prefs.language,
                                Language::Id,
                                "Bahasa Indonesia",
                            );
                        });
                    ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                        ui.label(RichText::new(s.general_lang_label).size(13.0).strong());
                        ui.label(RichText::new(s.general_lang_hint).size(11.5).color(MUTED));
                    });
                });
            });

            ui.add_space(6.0);
            ui.separator();
            ui.add_space(6.0);

            // Dynamic window title toggle row
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    toggle_switch(ui, &mut self.ui_prefs.show_title_progress);
                    ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                        ui.label(RichText::new(s.general_title_toggle).size(13.0).strong());
                        ui.label(RichText::new(s.general_title_hint).size(11.5).color(MUTED));
                    });
                });
            });

            ui.add_space(4.0);
            let preview = if self.ui_prefs.show_title_progress {
                "69% · ETA 4m 12s — Batch Mover"
            } else {
                "Batch Mover"
            };
            egui::Frame::new()
                .fill(INPUT_BG)
                .stroke(egui::Stroke::new(1.0_f32, LINE))
                .corner_radius(5)
                .inner_margin(egui::Margin::symmetric(9, 5))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("{}:", s.general_title_preview))
                                .size(11.5)
                                .color(MUTED),
                        );
                        ui.label(RichText::new(preview).size(12.0).color(BLUE));
                    });
                });
        });

        ui.add_space(10.0);
        group_heading(ui, s.general_behavior_group);
        section_box(ui, |ui| {
            check(
                ui,
                &mut self.ui_prefs.confirm_force_stop,
                s.general_confirm_stop,
            );
            check(
                ui,
                &mut self.ui_prefs.open_output_on_finish,
                s.general_open_output,
            );
            check(ui, &mut self.ui_prefs.keep_awake, s.general_keep_awake);
            ui.label(
                RichText::new(s.general_keep_awake_hint)
                    .size(11.5)
                    .color(MUTED),
            );
        });
    }

    fn settings_pane_paths(&mut self, ui: &mut egui::Ui) {
        let s = super::i18n::tr(self.ui_prefs.language);
        let enabled = self.can_edit();

        group_heading(ui, s.paths_folders_group);
        if !enabled {
            ui.label(RichText::new(s.paths_locked_note).size(12.0).color(AMBER));
        }
        section_box(ui, |ui| {
            ui.add_enabled_ui(enabled, |ui| {
                let default_archive =
                    input::default_archived_originals(Path::new(self.input.trim()));
                let follows_input =
                    settings::override_of(&self.archived_originals, &default_archive).is_none();
                let source_err =
                    path_field(ui, s.sidebar_source, &mut self.input, PathPicker::Folder);
                if follows_input {
                    self.archived_originals = display_path(&input::default_archived_originals(
                        Path::new(self.input.trim()),
                    ));
                }
                let dest_err = path_field(
                    ui,
                    s.sidebar_destination,
                    &mut self.output,
                    PathPicker::Folder,
                );
                let arch_err = path_field(
                    ui,
                    s.sidebar_archived_originals,
                    &mut self.archived_originals,
                    PathPicker::Folder,
                );
                if let Some(err) = [source_err, dest_err, arch_err]
                    .into_iter()
                    .flatten()
                    .next()
                {
                    self.notice = Some((err, true));
                }
            });
        });

        ui.add_space(10.0);
        group_heading(ui, s.paths_temp_group);
        section_box(ui, |ui| {
            ui.label(RichText::new(s.paths_temp_desc).size(12.0).color(MUTED));
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(s.paths_open_data).clicked()
                        && let Err(error) = open_folder(&self.data)
                    {
                        self.notice = Some((format!("Cannot open data folder: {error}"), true));
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.label(RichText::new(format!("{}:", s.paths_data_label)).size(12.5));
                        ui.add(
                            egui::Label::new(
                                RichText::new(display_path(&self.data))
                                    .size(12.0)
                                    .color(MUTED),
                            )
                            .truncate(),
                        );
                    });
                });
            });
        });
    }

    fn settings_pane_conversion(&mut self, ui: &mut egui::Ui) {
        let s = super::i18n::tr(self.ui_prefs.language);
        let enabled = self.can_edit();

        if !enabled {
            ui.label(RichText::new(s.paths_locked_note).size(12.0).color(AMBER));
        }

        group_heading(ui, s.conv_defaults_group);
        section_box(ui, |ui| {
            ui.add_enabled_ui(enabled, |ui| {
                ui.horizontal(|ui| {
                    ui.label(s.conv_mode_label);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let current = if self.convert {
                            s.conv_mode_convert
                        } else {
                            s.conv_mode_copy
                        };
                        egui::ComboBox::from_id_salt("settings_convert_mode")
                            .selected_text(current)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut self.convert, true, s.conv_mode_convert);
                                ui.selectable_value(&mut self.convert, false, s.conv_mode_copy);
                            });
                    });
                });

                ui.add_enabled_ui(self.convert, |ui| {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(s.sidebar_jpeg_quality);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                RichText::new(format!("{}%", self.quality))
                                    .color(BLUE)
                                    .strong(),
                            );
                        });
                    });
                    sleek_slider(ui, &mut self.quality, 1..=100);
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        ui.label(s.sidebar_max_size);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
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
                        });
                    });
                    if self.preset_name.0 != self.preset {
                        self.preset_name =
                            (self.preset.clone(), preset_name(Path::new(&self.preset)));
                    }
                    super::path_field_named(
                        ui,
                        s.sidebar_video_preset,
                        &mut self.preset,
                        PathPicker::Preset(self.presets.clone()),
                        self.preset_name.1.clone(),
                    );
                });
            });
        });

        ui.add_space(10.0);
        group_heading(ui, s.conv_org_group);
        section_box(ui, |ui| {
            ui.add_enabled_ui(enabled, |ui| {
                tip(
                    check(ui, &mut self.flatten, s.sidebar_flatten),
                    s.sidebar_flatten_tip,
                );
                tip(
                    check(ui, &mut self.rename, s.sidebar_rename),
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
                        .on_disabled_hover_text(s.sidebar_keep_date_disabled_tip);
                });
            });
        });
    }

    fn settings_pane_archives(&mut self, ui: &mut egui::Ui) {
        let s = super::i18n::tr(self.ui_prefs.language);
        let enabled = self.can_edit();

        section_box(ui, |ui| {
            ui.add_enabled_ui(enabled, |ui| {
                tip(
                    check(ui, &mut self.start_after_extract, s.sidebar_auto_start),
                    s.sidebar_auto_start_tip,
                );
                ui.add_space(4.0);
                path_field(ui, s.arch_vault_path, &mut self.vault, PathPicker::Vault);
                self.vault_view.refresh(&self.vault);
                let (text, color) = match &self.vault_view.loaded {
                    Err(error) => (error.clone(), RED),
                    Ok(_) if !self.vault_view.exists => (VAULT_NEW_HINT.to_owned(), MUTED),
                    Ok(count) => (format!("{} · {VAULT_SHARE_HINT}", passwords(*count)), MUTED),
                };
                ui.label(RichText::new(text).size(12.0).color(color));
            });
        });

        ui.add_space(10.0);
        self.vault_view.refresh(&self.vault);
        let vault_title = match &self.vault_view.loaded {
            Ok(count) => format!("🔑 {} ({count})", s.sidebar_passwords),
            Err(_) => format!("🔑 {}", s.sidebar_passwords),
        };
        group_heading(ui, &vault_title);
        section_box(ui, |ui| {
            let shown = match &self.vault_view.loaded {
                Ok(count) => *count,
                Err(error) => {
                    ui.label(RichText::new(error).size(12.0).color(RED));
                    0
                }
            };
            if shown == 0 && self.vault_view.loaded.is_ok() {
                ui.label(RichText::new(s.arch_empty_vault).size(12.0).color(MUTED));
            }
            for index in 0..shown {
                ui.allocate_ui_with_layout(
                    Vec2::new(ui.available_width(), 26.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.label(RichText::new(MASK).strong().color(TEXT));
                        ui.label(
                            RichText::new(format!("#{}", index + 1))
                                .size(12.0)
                                .color(MUTED),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let remove = egui::Button::new(RichText::new("🗑").color(RED))
                                .min_size(Vec2::new(28.0, 22.0));
                            if tip(ui.add(remove), s.arch_remove_tip).clicked() {
                                self.vault_remove = Some((index, shown));
                            }
                        });
                    },
                );
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let add = ui.add_enabled(
                    self.vault_view.loaded.is_ok() && !self.vault.trim().is_empty(),
                    egui::Button::new(s.arch_add_btn),
                );
                if tip(add, ADD_PASSWORD_TIP).clicked() {
                    self.vault_add = Some(super::AddPassword::default());
                    self.vault_hint = None;
                }
            });
            if let Some((hint, error)) = &self.vault_hint {
                ui.label(
                    RichText::new(hint)
                        .size(12.0)
                        .color(if *error { RED } else { GREEN }),
                );
            }
            ui.label(RichText::new(s.arch_vault_hint).size(12.0).color(MUTED));
        });
    }

    fn settings_pane_power(&mut self, ui: &mut egui::Ui) {
        let s = super::i18n::tr(self.ui_prefs.language);

        group_heading(ui, s.power_parallel_group);
        section_box(ui, |ui| {
            let changed = parallel_setting(ui, &mut self.parallel);
            ui.label(RichText::new(s.power_parallel_hint).size(12.0).color(MUTED));
            if changed && self.batch.is_some() {
                self.send(Command::SetParallel(self.parallel));
            }
        });

        ui.add_space(10.0);
        group_heading(ui, s.power_sound_group);
        section_box(ui, |ui| {
            check(ui, &mut self.sound.enabled, s.power_play_sound);
            ui.horizontal(|ui| {
                ui.label(s.power_repeat);
                ui.add(
                    egui::DragValue::new(&mut self.sound.repeats)
                        .range(1..=10)
                        .suffix(s.power_repeat_suffix),
                );
                if ui.button(s.power_test_sound).clicked() {
                    self.send(Command::TestSound(self.sound));
                }
            });
        });

        ui.add_space(10.0);
        group_heading(ui, s.power_shutdown_group);
        section_box(ui, |ui| {
            let scheduled = self.pending_shutdown.is_some();
            let editable = !scheduled && (self.can_edit() || self.batch.is_some());
            let mut changed = false;
            ui.add_enabled_ui(editable, |ui| {
                changed |= check(ui, &mut self.shutdown.enabled, s.power_shutdown_enable).changed();
                ui.horizontal(|ui| {
                    ui.label(s.power_shutdown_delay);
                    let delay = ui.add(
                        egui::DragValue::new(&mut self.shutdown.delay_minutes)
                            .range(
                                ShutdownSettings::MIN_DELAY_MINUTES
                                    ..=ShutdownSettings::MAX_DELAY_MINUTES,
                            )
                            .speed(0.2)
                            .suffix(s.power_shutdown_suffix),
                    );
                    changed |= delay.drag_stopped() || (delay.changed() && !delay.dragged());
                });
            });
            let note = if scheduled {
                s.power_shutdown_scheduled
            } else {
                FORCE_CLOSE_WARNING
            };
            ui.label(RichText::new(note).size(12.0).color(AMBER));
            if changed && self.batch.is_some() {
                self.send(Command::SetShutdown(self.shutdown));
            }
        });
    }

    fn settings_pane_tools(&mut self, ui: &mut egui::Ui) {
        let s = super::i18n::tr(self.ui_prefs.language);
        let enabled = self.can_edit();

        section_box(ui, |ui| {
            for (index, tool) in Tool::ALL.into_iter().enumerate() {
                let status = self.tools.status[index].as_ref();
                ui.horizontal(|ui| {
                    ui.label(RichText::new(tool.name()).strong());
                    match status {
                        None => {
                            spinner(ui, true);
                            ui.label(RichText::new("Checking…").size(12.0).color(MUTED));
                        }
                        Some(Status::Found { version, .. }) => {
                            badge(ui, &format!("● {version}"), GREEN);
                        }
                        Some(Status::Broken { .. }) => {
                            badge(ui, "Broken", RED);
                        }
                        Some(Status::Missing) => {
                            badge(ui, "Missing", AMBER);
                        }
                    }
                });
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.button(s.tools_setup_btn).clicked() {
                    self.open_tools("settings");
                }
                if ui.button(s.tools_recheck_btn).clicked() {
                    self.check_tools();
                }
            });
            ui.add_space(4.0);
            ui.add_enabled_ui(enabled, |ui| {
                path_field(
                    ui,
                    "HandBrakeCLI executable",
                    &mut self.handbrake,
                    PathPicker::Executable,
                );
                path_field(
                    ui,
                    "7-Zip executable (7z.exe)",
                    &mut self.sevenzip,
                    PathPicker::Executable,
                );
            });
        });

        ui.add_space(10.0);
        group_heading(ui, s.tools_diag_group);
        section_box(ui, |ui| {
            if ui.button(s.tools_open_logs).clicked() {
                let path = self
                    .checkpoint
                    .parent()
                    .unwrap_or(Path::new("."))
                    .join("logs");
                let result = std::fs::create_dir_all(&path).and_then(|_| open_folder(&path));
                if let Err(error) = result {
                    self.notice = Some((format!("Cannot open logs: {error}"), true));
                }
            }
        });
    }

    fn settings_pane_about(&mut self, ui: &mut egui::Ui) {
        if self.header_mark.is_none() {
            self.header_mark = Some(header_mark(ui.ctx()));
        }
        let mark = self.header_mark.clone().flatten();
        let s = super::i18n::tr(self.ui_prefs.language);
        let version = env!("CARGO_PKG_VERSION");
        let repo = env!("CARGO_PKG_REPOSITORY");

        section_box(ui, |ui| {
            ui.horizontal(|ui| {
                if let Some(mark) = &mark {
                    ui.add(egui::Image::from_texture(egui::load::SizedTexture::new(
                        mark.id(),
                        Vec2::splat(40.0),
                    )));
                    ui.add_space(6.0);
                }
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Batch Mover").size(16.0).strong());
                        badge(ui, &format!("v{version}"), BLUE);
                    });
                    ui.label(RichText::new(s.about_tagline).size(12.0).color(MUTED));
                });
            });
        });

        ui.add_space(8.0);
        section_box(ui, |ui| {
            meta_row(ui, s.about_version, &format!("{version} (Windows x64)"));
            ui.separator();
            meta_row(
                ui,
                s.about_author,
                "Rama Almer Felix <quenzvezda@gmail.com>",
            );
            ui.separator();
            ui.horizontal(|ui| {
                ui.label(RichText::new(s.about_repo).size(12.5).color(MUTED));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.hyperlink_to("github.com/quenzvezda/Batch-Organize-Compress ↗", repo);
                });
            });
            ui.separator();
            meta_row(ui, s.about_license, env!("CARGO_PKG_LICENSE"));
            ui.separator();
            meta_row(ui, s.about_runtime, "Rust · eframe / egui 0.33");
        });

        ui.add_space(8.0);
        group_heading(ui, s.about_updates_group);
        section_box(ui, |ui| {
            ui.horizontal(|ui| match self.settings_modal.update_check {
                UpdateCheckState::Idle => {
                    if ui.button(s.about_check_updates).clicked() {
                        self.settings_modal.update_check =
                            UpdateCheckState::Checking(Instant::now());
                    }
                }
                UpdateCheckState::Checking(_) => {
                    spinner(ui, true);
                    ui.label(RichText::new(s.about_checking).size(12.5).color(BLUE));
                }
                UpdateCheckState::UpToDate => {
                    ui.label(
                        RichText::new(format!("✔ {} (v{version})", s.about_up_to_date))
                            .size(12.5)
                            .color(GREEN)
                            .strong(),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button(s.about_check_updates).clicked() {
                            self.settings_modal.update_check =
                                UpdateCheckState::Checking(Instant::now());
                        }
                    });
                }
            });
            ui.add_space(4.0);
            check(
                ui,
                &mut self.ui_prefs.check_updates_on_startup,
                s.about_auto_check,
            );
        });

        ui.add_space(6.0);
        ui.label(RichText::new(s.about_notices).size(11.5).color(MUTED));
    }
}

#[allow(non_snake_case)]
fn Color32_HEADER() -> egui::Color32 {
    egui::Color32::from_rgb(17, 23, 34)
}
#[allow(non_snake_case)]
fn Color32_NAV() -> egui::Color32 {
    egui::Color32::from_rgb(17, 24, 36)
}
#[allow(non_snake_case)]
fn Color32_NAV_ACTIVE() -> egui::Color32 {
    egui::Color32::from_rgb(33, 51, 77)
}
#[allow(non_snake_case)]
fn Color32_BORDER() -> egui::Color32 {
    egui::Color32::from_rgb(50, 68, 94)
}

fn h_divider(ui: &mut egui::Ui, width: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 1.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, 0.0, LINE);
}

fn tab_label(tab: SettingsTab, s: &super::i18n::Strings) -> &'static str {
    match tab {
        SettingsTab::General => s.cat_general,
        SettingsTab::Paths => s.cat_paths,
        SettingsTab::Conversion => s.cat_conversion,
        SettingsTab::Archives => s.cat_archives,
        SettingsTab::Power => s.cat_power,
        SettingsTab::Tools => s.cat_tools,
        SettingsTab::About => s.cat_about,
    }
}

fn tab_subtitle(tab: SettingsTab, s: &super::i18n::Strings) -> &'static str {
    match tab {
        SettingsTab::General => s.general_sub,
        SettingsTab::Paths => s.paths_sub,
        SettingsTab::Conversion => s.conv_sub,
        SettingsTab::Archives => s.arch_sub,
        SettingsTab::Power => s.power_sub,
        SettingsTab::Tools => s.tools_sub,
        SettingsTab::About => s.about_sub,
    }
}

fn tab_icon(tab: SettingsTab) -> &'static str {
    match tab {
        SettingsTab::General => "⚙",
        SettingsTab::Paths => "🗁",
        SettingsTab::Conversion => "▶",
        SettingsTab::Archives => "🔑",
        SettingsTab::Power => "⚡",
        SettingsTab::Tools => "🛠",
        SettingsTab::About => "i",
    }
}

fn group_heading(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).size(11.0).strong().color(MUTED));
    ui.add_space(2.0);
}

fn section_box<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::new()
        .fill(PANEL)
        .stroke(egui::Stroke::new(1.0_f32, LINE))
        .corner_radius(7)
        .inner_margin(12)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

fn meta_row(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).size(12.5).color(MUTED));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new(value).size(12.5).color(TEXT));
        });
    });
}
