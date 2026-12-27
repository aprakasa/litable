//! The dialog that saves a query under a name.

use cpui::Ui;

use super::{
    Shared,
    dialog::{Outcome, footer, sql_preview},
};
use crate::i18n::tr;

pub struct FavoriteDialog {
    name: String,
    sql: String,
    opened: bool,
}

impl FavoriteDialog {
    pub fn new(sql: String) -> Self {
        Self {
            name: String::new(),
            sql,
            opened: false,
        }
    }

    pub fn show(&mut self, ui: &mut Ui<'_>, shared: &mut Shared) -> Option<Outcome> {
        let input = ui
            .text_input(&mut self.name)
            .placeholder(tr!("favorite.name"))
            .aria_label(tr!("favorite.name"))
            .response();
        if !std::mem::replace(&mut self.opened, true) {
            ui.focus_on_open(&input);
        }
        sql_preview(ui, &self.sql);
        let name = self.name.trim();
        if shared.settings.favorites.contains_key(name) {
            ui.text(tr!("favorite.replaces")).text_sm().muted();
        }
        let confirmed = match footer(ui, &tr!("edit.save"), false, false) {
            Some(false) => return Some(Outcome::Done),
            confirmed => confirmed.is_some() || input.submitted(),
        };
        if !confirmed || name.is_empty() {
            return None;
        }
        shared.settings.update(|settings| {
            let sql = self.sql.clone();
            settings.favorites.insert(name.to_owned(), sql);
        });
        Some(Outcome::Done)
    }
}
