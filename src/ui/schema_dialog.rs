//! The dialogs that create a table, or add or rename something in one.

use anyhow::Result;
use cpui::{IconName, Ui};

use super::{
    Job, Shared,
    dialog::{Outcome, footer, sql_preview},
    table_tab::icon_button,
};
use crate::db::{
    Database,
    alter::{Change, KINDS, NewColumn},
};
use crate::i18n::tr;

pub struct SchemaDialog {
    database: Database,
    change: Change,
    error: Option<String>,
    saving: Option<Job<Result<()>>>,
    opened: bool,
}

impl SchemaDialog {
    /// The change starts with empty names for the user to fill in.
    pub fn new(database: Database, change: Change) -> Self {
        Self {
            database,
            change,
            error: None,
            saving: None,
            opened: false,
        }
    }

    pub fn create_table(database: Database) -> Self {
        let mut id = NewColumn::new("id", "INTEGER");
        id.primary_key = true;
        let change = Change::CreateTable {
            table: String::new(),
            columns: vec![id, NewColumn::new("", "TEXT")],
        };
        Self::new(database, change)
    }

    pub fn title(&self) -> String {
        match &self.change {
            Change::CreateTable { .. } => tr!("schema.create_title"),
            Change::AddColumn { table, .. } => tr!("schema.add_title", table = table),
            Change::RenameTable { table: name, .. }
            | Change::RenameColumn { column: name, .. }
            | Change::DropTable { table: name }
            | Change::DropColumn { column: name, .. } => tr!("schema.rename_title", name = name),
        }
    }

    fn save(&mut self, shared: &Shared) {
        if self.saving.is_some() {
            return;
        }
        if let Err(error) = self.change.check() {
            self.error = Some(crate::db::message(&error));
            return;
        }
        let (database, change) = (self.database.clone(), self.change.clone());
        self.saving = Some(shared.run(move || change.apply(&database.connect()?)));
    }

    pub fn show(&mut self, ui: &mut Ui<'_>, shared: &Shared) -> Option<Outcome> {
        match Job::poll(&mut self.saving) {
            Some(Ok(())) => return Some(Outcome::Altered(self.change.clone())),
            Some(Err(error)) => self.error = Some(crate::db::message(&error)),
            None => {}
        }
        let before = self.change.clone();
        let first = !std::mem::replace(&mut self.opened, true);
        let mut submitted = match &mut self.change {
            Change::CreateTable { table, columns } => {
                let submitted = name_input(ui, table, &tr!("schema.table_name"), first);
                show_columns(ui, columns) || submitted
            }
            Change::AddColumn { column, .. } => show_column(ui, column, first, false),
            Change::RenameTable { name, .. } | Change::RenameColumn { name, .. } => {
                name_input(ui, name, &tr!("schema.new_name"), first)
            }
            Change::DropTable { .. } | Change::DropColumn { .. } => false,
        };
        if self.change != before {
            self.error = None;
        }
        sql_preview(ui, &self.change.sql());
        if let Some(error) = &self.error {
            ui.alert(error).danger();
        }
        let confirm = match &self.change {
            Change::CreateTable { .. } => tr!("schema.create"),
            Change::AddColumn { .. } => tr!("insert.save"),
            _ => tr!("schema.rename"),
        };
        match footer(ui, &confirm, false, self.saving.is_some()) {
            Some(true) => submitted = true,
            Some(false) => return Some(Outcome::Done),
            None => {}
        }
        if submitted {
            self.save(shared);
        }
        None
    }
}

/// Returns whether Enter was pressed.
fn name_input(ui: &mut Ui<'_>, name: &mut String, label: &str, focus: bool) -> bool {
    let input = ui.text_input(name).placeholder(label).aria_label(label);
    let input = input.response();
    if focus {
        ui.focus_on_open(&input);
    }
    input.submitted()
}

fn show_columns(ui: &mut Ui<'_>, columns: &mut Vec<NewColumn>) -> bool {
    let mut submitted = false;
    let mut removed = None;
    let height = (columns.len() as f32 * 68. - 8.).min(300.);
    let count = columns.len();
    ui.scroll().w_fill().h(height).gap(8).children(|ui| {
        for (ix, column) in columns.iter_mut().enumerate() {
            ui.key(ix, |ui| {
                ui.row().w_fill().gap(4).children(|ui| {
                    ui.column().w_fill().gap(4).children(|ui| {
                        submitted |= show_column(ui, column, false, true);
                    });
                    let remove = icon_button(ui, IconName::Close, tr!("schema.remove_column"));
                    if remove.disabled(count == 1).clicked() {
                        removed = Some(ix);
                    }
                });
            });
        }
    });
    if let Some(ix) = removed {
        columns.remove(ix);
    }
    let add = ui.button(tr!("schema.another_column")).ghost().small();
    if add.icon(IconName::Plus).clicked() {
        columns.push(NewColumn::new("", "TEXT"));
    }
    submitted
}

fn show_column(ui: &mut Ui<'_>, column: &mut NewColumn, focus: bool, with_key: bool) -> bool {
    let mut submitted = false;
    ui.row().w_fill().gap(8).items_center().children(|ui| {
        submitted = name_input(ui, &mut column.name, &tr!("schema.column_name"), focus);
        let kinds = KINDS.map(|kind| (kind, kind));
        ui.select(&mut column.kind, &kinds)
            .w(120)
            .aria_label(tr!("structure.type"));
    });
    ui.row().w_fill().gap(12).items_center().children(|ui| {
        if with_key {
            ui.checkbox(&mut column.primary_key, tr!("structure.primary_key"));
        }
        ui.checkbox(&mut column.not_null, tr!("structure.required"));
        let default = ui
            .text_input(&mut column.default)
            .small()
            .placeholder(tr!("structure.default"))
            .aria_label(tr!("structure.default"));
        submitted |= default.submitted();
    });
    submitted
}
