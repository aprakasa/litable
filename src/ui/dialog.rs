//! The dialogs, of which at most one is open.

use cpui::Ui;

use super::{
    Shared,
    d1_dialog::D1Dialog,
    edit_dialog::EditDialog,
    favorite_dialog::FavoriteDialog,
    help_dialog::{AboutDialog, show_shortcuts},
    import_dialog::{ImportDialog, ImportJob, Imported},
    insert_dialog::InsertDialog,
    pick_dialog::PickDialog,
    schema_dialog::SchemaDialog,
};
use crate::db::{Database, alter::Change, d1::Remote, edit::Edit, local_d1::LocalD1};
use crate::i18n::tr;

pub enum Dialog {
    Edit(Box<EditDialog>),
    Insert(InsertDialog),
    Schema(Box<SchemaDialog>),
    Import(Box<ImportDialog>),
    D1(D1Dialog),
    PickLocalD1(PickDialog),
    Favorite(FavoriteDialog),
    Confirm(Confirm),
    Shortcuts,
    About(AboutDialog),
}

/// A question before something that cannot be undone.
pub struct Confirm {
    pub title: String,
    pub description: String,
    pub sql: Option<String>,
    pub confirm: String,
    pub action: Action,
}

#[derive(Clone)]
pub enum Action {
    Apply {
        tab: u64,
        database: Database,
        edit: Box<Edit>,
    },
    Alter {
        database: Database,
        change: Change,
    },
    Run {
        tab: u64,
        statements: Vec<String>,
    },
    CloseTab(u64),
    CloseDatabase,
    Quit,
}

/// How a dialog ended.
pub enum Outcome {
    /// Nothing is left to do, also when the user cancelled.
    Done,
    /// A tab's data was changed.
    Saved(u64),
    /// A table was created or changed.
    Altered(Change),
    Imported(Imported),
    /// The dialog was closed before the import finished.
    Importing(ImportJob),
    Connect(Remote),
    OpenLocal(LocalD1),
    Confirmed(Action),
}

impl Dialog {
    pub fn show(&mut self, ui: &mut Ui<'_>, key: u64, shared: &mut Shared) -> Option<Outcome> {
        let title = match self {
            Dialog::Edit(dialog) => dialog.title(),
            Dialog::Insert(dialog) => dialog.title(),
            Dialog::Schema(dialog) => dialog.title(),
            Dialog::Import(dialog) => dialog.title(),
            Dialog::D1(_) => tr!("d1.title"),
            Dialog::PickLocalD1(_) => tr!("local_d1.choose"),
            Dialog::Favorite(_) => tr!("favorite.save"),
            Dialog::Confirm(confirm) => confirm.title.clone(),
            Dialog::Shortcuts => tr!("help.shortcuts"),
            Dialog::About(_) => tr!("help.about"),
        };
        let outcome = ui.dialog(key).title(title).children(|ui| {
            ui.column().w_fill().gap(12).children(|ui| match self {
                Dialog::Edit(dialog) => dialog.show(ui, shared),
                Dialog::Insert(dialog) => dialog.show(ui, shared),
                Dialog::Schema(dialog) => dialog.show(ui, shared),
                Dialog::Import(dialog) => dialog.show(ui, shared),
                Dialog::D1(dialog) => dialog.show(ui, shared),
                Dialog::PickLocalD1(dialog) => dialog.show(ui),
                Dialog::Favorite(dialog) => dialog.show(ui, shared),
                Dialog::Confirm(confirm) => confirm.show(ui),
                Dialog::Shortcuts => show_shortcuts(ui),
                Dialog::About(dialog) => dialog.show(ui, shared),
            })
        });
        if ui.dialog_dismissed(key) {
            return Some(match self {
                Dialog::Import(dialog) => dialog.cancel(),
                _ => Outcome::Done,
            });
        }
        outcome.flatten()
    }
}

impl Confirm {
    fn show(&self, ui: &mut Ui<'_>) -> Option<Outcome> {
        ui.text(&self.description).w_fill().muted();
        if let Some(sql) = &self.sql {
            sql_preview(ui, sql);
        }
        match footer(ui, &self.confirm, true, false) {
            Some(true) => Some(Outcome::Confirmed(self.action.clone())),
            Some(false) => Some(Outcome::Done),
            None => None,
        }
    }
}

/// The only button of a dialog that has nothing to confirm.
pub fn close_button(ui: &mut Ui<'_>, label: &str) -> bool {
    ui.row()
        .w_fill()
        .justify_end()
        .children(|ui| ui.button(label).outline().clicked())
}

/// The buttons of a dialog. Returns `true` to go on and `false` to cancel.
pub fn footer(ui: &mut Ui<'_>, confirm: &str, danger: bool, busy: bool) -> Option<bool> {
    ui.row().w_fill().gap(8).justify_end().children(|ui| {
        let cancel = ui.button(tr!("common.cancel")).outline();
        // Something dangerous needs a deliberate choice, not just Enter.
        let cancel = cancel.response();
        if danger {
            ui.focus_on_open(&cancel);
        }
        if cancel.clicked() {
            return Some(false);
        }
        let button = ui.button(confirm).loading(busy);
        let button = if danger {
            button.danger()
        } else {
            button.primary()
        };
        button.clicked().then_some(true)
    })
}

/// A box with the SQL that is about to run.
pub fn sql_preview(ui: &mut Ui<'_>, sql: &str) {
    const MAX_CHARS: usize = 1500;
    let shown = match sql.char_indices().nth(MAX_CHARS) {
        Some((end, _)) => &sql[..end],
        None => sql,
    };
    let more = if shown.len() < sql.len() { "…" } else { "" };
    ui.column()
        .w_fill()
        .max_h(160)
        .overflow_hidden()
        .p(8)
        .rounded_md()
        .bg_muted()
        .children(|ui| {
            ui.text(format_args!("{shown}{more}"))
                .w_fill()
                .text_sm()
                .mono();
        });
}
