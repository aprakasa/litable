//! The dialog that edits one cell. The SQL is always visible before it runs.

use anyhow::Result;
use cpui::Ui;
use rusqlite::types::Value;

use super::{
    Job, SECONDARY_ENTER, Shared,
    dialog::{Outcome, footer, sql_preview},
    take_submit,
};
use crate::db::{
    Database,
    edit::{Edit, InputKind},
    schema::{ColumnInfo, TableInfo},
    value::Cell,
};
use crate::i18n::tr;

pub struct EditDialog {
    tab: u64,
    database: Database,
    table: TableInfo,
    key_values: Vec<Value>,
    column: ColumnInfo,
    kind: InputKind,
    replaces_blob: bool,
    text: String,
    error: Option<String>,
    saving: Option<Job<Result<()>>>,
    opened: bool,
}

impl EditDialog {
    pub fn new(
        tab: u64,
        database: Database,
        table: TableInfo,
        key_values: Vec<Value>,
        column: ColumnInfo,
        cell: &Cell,
    ) -> Self {
        let kind = match cell {
            Cell::Integer(_) => InputKind::Integer,
            Cell::Real(_) => InputKind::Real,
            Cell::Text(_) => InputKind::Text,
            Cell::Null | Cell::Blob { .. } => InputKind::for_column(&column),
        };
        let text = match cell {
            Cell::Null | Cell::Blob { .. } => String::new(),
            cell => cell.full(),
        };
        Self {
            tab,
            database,
            table,
            key_values,
            column,
            kind,
            replaces_blob: matches!(cell, Cell::Blob { .. }),
            text,
            error: None,
            saving: None,
            opened: false,
        }
    }

    pub fn title(&self) -> String {
        tr!(
            "edit.title",
            table = self.table.name,
            column = self.column.name
        )
    }

    fn edit(&self) -> Result<Edit> {
        let value = self.kind.parse(&self.text)?;
        Edit::update(
            &self.table,
            self.key_values.clone(),
            &self.column.name,
            value,
        )
    }

    fn save(&mut self, shared: &Shared) {
        if self.saving.is_some() {
            return;
        }
        match self.edit() {
            Ok(edit) => {
                let database = self.database.clone();
                self.saving = Some(shared.run(move || edit.apply(&mut database.connect()?)));
            }
            Err(error) => self.error = Some(crate::db::message(&error)),
        }
    }

    pub fn show(&mut self, ui: &mut Ui<'_>, shared: &Shared) -> Option<Outcome> {
        match Job::poll(&mut self.saving) {
            Some(Ok(())) => return Some(Outcome::Saved(self.tab)),
            Some(Err(error)) => self.error = Some(crate::db::message(&error)),
            None => {}
        }
        // Enter adds a line to the text, so saving uses Ctrl+Enter.
        if take_submit(ui).is_some() {
            self.save(shared);
        }
        ui.row().w_fill().gap(16).items_center().children(|ui| {
            let changed = ui
                .radio_group(&mut self.kind)
                .horizontal()
                .children(|group| {
                    for kind in InputKind::ALL {
                        group.item(kind, kind.label());
                    }
                });
            if changed {
                self.error = None;
            }
            let declared = &self.column.declared_type;
            if !declared.is_empty() {
                ui.spacer();
                ui.text(tr!("edit.column_type", declared = declared))
                    .text_sm()
                    .muted();
            }
        });
        let input = ui
            .textarea(&mut self.text)
            .multiline(6)
            .aria_label(tr!("edit.new_value"))
            .disabled(self.kind == InputKind::Null)
            .response();
        if !std::mem::replace(&mut self.opened, true) {
            ui.focus_on_open(&input);
        }
        if input.changed() {
            // Typing means the user wants a value, not NULL.
            if self.kind == InputKind::Null {
                self.kind = InputKind::for_column(&self.column);
            }
            self.error = None;
        }
        if self.replaces_blob {
            ui.alert(tr!("edit.replaces_blob")).warning();
        }
        let preview = match self.edit() {
            Ok(edit) => edit.preview(),
            Err(error) => format!("-- {}", crate::db::message(&error)),
        };
        sql_preview(ui, &preview);
        if let Some(error) = &self.error {
            ui.alert(error).danger();
        }
        let save = format!("{}  {SECONDARY_ENTER}", tr!("edit.save"));
        match footer(ui, &save, false, self.saving.is_some()) {
            Some(true) => self.save(shared),
            Some(false) => return Some(Outcome::Cancelled),
            None => {}
        }
        None
    }
}
