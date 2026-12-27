//! The list of shortcuts, and what there is to know about Litable.

use anyhow::Result;
use cpui::{IconName, Shortcut, Ui};

use super::{
    Job, Shared,
    dialog::{Outcome, close_button},
};
use crate::i18n::tr;
use crate::updates::{self, VERSION};

pub fn show_shortcuts(ui: &mut Ui<'_>) -> Option<Outcome> {
    let shortcuts = [
        ("mod-o", tr!("workspace.open")),
        ("mod-shift-n", tr!("workspace.create")),
        ("mod-t", tr!("workspace.new_query")),
        ("mod-w", tr!("help.close_tab")),
        ("mod-shift-w", tr!("workspace.close_database")),
        ("ctrl-tab", tr!("help.next_tab")),
        ("ctrl-shift-tab", tr!("help.previous_tab")),
        ("f5", tr!("table.refresh")),
        ("mod-enter", tr!("query.run_hint")),
        ("mod-shift-enter", tr!("query.run_all")),
        ("enter", tr!("grid.edit_cell")),
        ("delete", tr!("table.delete_rows")),
        ("shift-down", tr!("help.select_rows")),
        ("mod-c", tr!("grid.copy_cell")),
        ("mod-shift-c", tr!("help.copy_rows")),
        ("mod-g", tr!("help.open_reference")),
        ("mod-i", tr!("grid.show_row_panel")),
    ];
    ui.scroll().w_fill().h(440).gap(6).children(|ui| {
        for (keys, action) in &shortcuts {
            ui.row().w_fill().gap(12).items_center().children(|ui| {
                // Menus use the dots for what opens a dialog.
                let action = action.trim_end_matches('…');
                ui.text(action).w_fill().text_sm();
                if let Some(shortcut) = Shortcut::parse(keys) {
                    ui.kbd(shortcut);
                }
            });
        }
    });
    close_button(ui, &tr!("common.close")).then_some(Outcome::Done)
}

#[derive(Default)]
pub struct AboutDialog {
    checking: Option<Job<Result<Option<String>>>>,
    /// What the check found.
    answer: Option<String>,
}

impl AboutDialog {
    pub fn show(&mut self, ui: &mut Ui<'_>, shared: &mut Shared) -> Option<Outcome> {
        if let Some(result) = Job::poll(&mut self.checking) {
            self.answer = Some(match result {
                Ok(Some(version)) => tr!("update.available", version = version),
                Ok(None) => tr!("update.none"),
                Err(error) => crate::db::message(&error),
            });
        }
        ui.text(tr!("help.version", version = VERSION))
            .font_semibold();
        ui.text(tr!("help.description")).w_fill().muted();
        ui.text(format_args!(
            "© 2026 Arya Prakasa · {} MIT",
            tr!("help.license")
        ))
        .text_sm()
        .muted();
        ui.row().w_fill().gap(8).children(|ui| {
            let page = ui.button(tr!("help.project_page")).outline().small();
            if page.icon(IconName::ExternalLink).clicked()
                && let Err(error) = updates::open_project_page()
            {
                shared.error(&error);
            }
            let check = ui.button(tr!("update.check")).outline().small();
            if check.loading(self.checking.is_some()).clicked() {
                self.checking = Some(shared.run(updates::newer));
            }
        });
        if let Some(answer) = &self.answer {
            ui.text(answer).w_fill();
        }
        let mut automatic = shared.settings.check_updates;
        if ui
            .checkbox(&mut automatic, tr!("update.automatic"))
            .changed()
        {
            shared
                .settings
                .update(|settings| settings.check_updates = automatic);
        }
        ui.text(tr!("update.privacy")).w_fill().text_sm().muted();
        close_button(ui, &tr!("common.close")).then_some(Outcome::Done)
    }
}
