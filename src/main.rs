// Release builds do not open a console window on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod db;
mod http;
mod i18n;
mod secrets;
mod settings;
mod ui;
mod updates;

use std::path::PathBuf;

use settings::Settings;
use ui::workspace::{Workspace, appearance, locale};

rust_i18n::i18n!("locales", fallback = "en");

fn main() -> Result<(), cpui::Error> {
    // `litable file.db`, also used when a file is opened from Explorer.
    let path = std::env::args_os().nth(1).map(PathBuf::from);
    // Automated sessions must not change the user's settings.
    let settings = if cfg!(feature = "driver") {
        Settings::default()
    } else {
        Settings::load()
    };
    i18n::set_current(settings.language);

    let options = cpui::Options::new("Litable")
        .size(1200, 780)
        .min_size(900, 560)
        .centered()
        // Matches the .desktop file, so Linux shows the right icon.
        .app_id("litable")
        .appearance(appearance(settings.dark))
        .locale(locale(settings.language))
        .keymap(ui::keymap());
    let options = match cpui::Bitmap::from_png(include_bytes!("../assets/litable.png")) {
        Ok(icon) => options.icon(icon),
        Err(_) => options,
    };
    let mut workspace = Workspace::new(settings);
    if let Some(path) = path {
        workspace.open_path(path);
    }
    cpui::run(options, workspace)
}
