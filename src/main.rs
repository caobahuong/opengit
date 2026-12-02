// Hide the console window of the app itself on Windows release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod config;
mod diff_parser;
mod git_runner;
mod launcher;
mod ui;
mod worktree_parser;

fn main() -> eframe::Result {
    let native_options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([1000.0, 600.0])
            .with_min_inner_size([860.0, 420.0])
            .with_icon(eframe::egui::IconData {
                rgba: include_bytes!("../assets/icon_128.rgba").to_vec(),
                width: 128,
                height: 128,
            }),
        ..Default::default()
    };
    eframe::run_native(
        "OpenGit",
        native_options,
        Box::new(|creation_context| Ok(Box::new(ui::OpenGitApp::new(creation_context)))),
    )
}
