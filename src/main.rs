// Release builds do not open a console window on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod db;
mod i18n;
mod secrets;
mod settings;
mod ui;

use std::path::PathBuf;

use gpui_kit::{
    AppContext as _, Bounds, TaskExt as _, WindowBounds, WindowOptions, component::TitleBar, px,
    size,
};

use settings::Settings;
use ui::workspace::{Workspace, set_dark};

rust_i18n::i18n!("locales", fallback = "en");

fn main() {
    // `litable file.db`, also used when a file is opened from Explorer.
    let path = std::env::args_os().nth(1).map(PathBuf::from);

    gpui_kit::application()
        .with_assets(ui::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            ui::bind_keys(cx);
            // Automated sessions must not change the user's settings.
            let settings = if cfg!(feature = "driver") {
                Settings::default()
            } else {
                Settings::load()
            };
            if let Some(dark) = settings.dark {
                set_dark(dark, None, cx);
            }
            i18n::set_current(settings.language);
            cx.set_global(settings);

            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1200.), px(780.)),
                    cx,
                ))),
                window_min_size: Some(size(px(900.), px(560.))),
                // Matches the .desktop file, so Linux shows the right icon.
                app_id: Some("litable".into()),
                ..TitleBar::window_options()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                window.set_window_title("Litable");
                cx.new(|cx| {
                    let mut workspace = Workspace::new(window, cx);
                    if let Some(path) = path {
                        workspace.open_path(path, window, cx);
                    }
                    workspace
                })
            })
            .detach_and_log_err(cx);
        });
}
