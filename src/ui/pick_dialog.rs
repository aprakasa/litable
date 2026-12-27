//! The dialog to choose one of several local D1 databases.

use cpui::{IconName, Ui};

use super::{
    dialog::{Outcome, close_button},
    workspace::shorten_start,
};
use crate::db::local_d1::{self, LocalD1};
use crate::i18n::tr;

pub struct PickDialog {
    pub databases: Vec<LocalD1>,
}

impl PickDialog {
    pub fn show(&self, ui: &mut Ui<'_>) -> Option<Outcome> {
        let mut chosen = None;
        let height = (self.databases.len() as f32 * 56.).min(320.);
        ui.scroll().w_fill().h(height).gap(4).children(|ui| {
            for database in &self.databases {
                ui.key(&database.path, |ui| {
                    ui.column().w_fill().children(|ui| {
                        let name = display_name(database);
                        let button = ui.button(name).ghost().icon(IconName::Database);
                        if button.clicked() {
                            chosen = Some(database.clone());
                        }
                        let project = local_d1::project(&database.path).display().to_string();
                        ui.row().w_fill().px(16).children(|ui| {
                            ui.text(shorten_start(&project, 64))
                                .text_size(12)
                                .muted()
                                .truncate();
                        });
                    });
                });
            }
        });
        if close_button(ui, &tr!("common.cancel")) {
            return Some(Outcome::Done);
        }
        chosen.map(Outcome::OpenLocal)
    }
}

/// Files that no configuration mentions only have the start of their hash.
fn display_name(database: &LocalD1) -> String {
    database.name.clone().unwrap_or_else(|| {
        let file = database.path.file_stem().unwrap_or_default();
        let start: String = file.to_string_lossy().chars().take(12).collect();
        tr!("local_d1.unknown", file = start)
    })
}
