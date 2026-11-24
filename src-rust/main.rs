#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod fonts;
mod ui;

use batch_mover::runtime;
use eframe::egui;

fn main() -> eframe::Result {
    let locations = match runtime::discover() {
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
    eframe::run_native(
        "Batch Mover",
        eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default()
                .with_inner_size([1280.0, 860.0])
                .with_min_inner_size([1000.0, 700.0])
                .with_icon(ui::icon()),
            ..Default::default()
        },
        Box::new(move |cc| {
            let fonts = ui::configure(&cc.egui_ctx);
            Ok(Box::new(ui::App::new(locations, fonts)))
        }),
    )
}
