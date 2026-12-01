#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod fonts;
mod ui;

use batch_mover::{runtime, settings};
use eframe::egui;

fn main() -> eframe::Result {
    let mut locations = match runtime::discover() {
        Ok(locations) => locations,
        Err(error) => {
            rfd::MessageDialog::new()
                .set_title("Batch Mover could not start")
                .set_description(format!("{error:#}"))
                .set_level(rfd::MessageLevel::Error)
                .show();
            return Ok(());
        }
    };
    // Read before the window exists: it opens with the remembered size. The remembered
    // position is checked against the monitors and applied on the first frame (`ui`).
    let loaded = settings::load(&locations.settings);
    // The former default vault beside the app is copied to the data folder once, unless the
    // user chose a vault of their own (an installed app folder is read-only).
    locations.migrate_vault(loaded.settings.setup.vault.is_some());
    eframe::run_native(
        "Batch Mover",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_inner_size(loaded.settings.window_size())
                .with_min_inner_size(settings::MIN_WINDOW)
                .with_icon(ui::icon()),
            ..Default::default()
        },
        Box::new(move |cc| {
            let fonts = ui::configure(&cc.egui_ctx);
            Ok(Box::new(ui::App::new(locations, fonts, loaded)))
        }),
    )
}
