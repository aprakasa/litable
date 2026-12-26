//! The dialog that adds one row.

use anyhow::Result;
use cpui::Ui;
use rusqlite::types::Value;

use super::{
    Job, Shared,
    dialog::{Outcome, footer, sql_preview},
};
use crate::db::{
    Database,
    edit::{Edit, InputKind},
    schema::{ColumnInfo, TableInfo},
};
use crate::i18n::tr;

struct Field {
    column: ColumnInfo,
    placeholder: String,
    text: String,
}

pub struct InsertDialog {
    tab: u64,
    database: Database,
    table: String,
    fields: Vec<Field>,
    error: Option<String>,
    saving: Option<Job<Result<()>>>,
    opened: bool,
}

impl InsertDialog {
    pub fn new(tab: u64, database: Database, table: &TableInfo) -> Self {
        let fields = table
            .columns
            .iter()
            .filter(|column| !column.generated)
            .map(|column| Field {
                column: column.clone(),
                placeholder: placeholder(column, table),
                text: String::new(),
            })
            .collect();
        Self {
            tab,
            database,
            table: table.name.clone(),
            fields,
            error: None,
            saving: None,
            opened: false,
        }
    }

    pub fn title(&self) -> String {
        tr!("insert.title", table = self.table)
    }

    fn edit(&self) -> Edit {
        let values = self
            .fields
            .iter()
            .filter(|field| !field.text.is_empty())
            .map(|Field { column, text, .. }| {
                // Numbers are written as numbers; for anything else, SQLite decides
                // whether it fits the column.
                let value = InputKind::for_column(column)
                    .parse(text)
                    .unwrap_or_else(|_| Value::Text(text.clone()));
                (column.name.clone(), value)
            })
            .collect();
        Edit::Insert {
            table: self.table.clone(),
            values,
        }
    }

    fn save(&mut self, shared: &Shared) {
        if self.saving.is_none() {
            let edit = self.edit();
            let database = self.database.clone();
            self.saving = Some(shared.run(move || edit.apply(&mut database.connect()?)));
        }
    }

    pub fn show(&mut self, ui: &mut Ui<'_>, shared: &Shared) -> Option<Outcome> {
        match Job::poll(&mut self.saving) {
            Some(Ok(())) => return Some(Outcome::Saved(self.tab)),
            Some(Err(error)) => self.error = Some(crate::db::message(&error)),
            None => {}
        }
        let first = !std::mem::replace(&mut self.opened, true);
        let mut submitted = false;
        let height = (self.fields.len() as f32 * 40.).min(360.);
        ui.scroll().w_fill().h(height).gap(8).children(|ui| {
            for (ix, field) in self.fields.iter_mut().enumerate() {
                ui.key(ix, |ui| {
                    ui.row().w_fill().gap(12).items_center().children(|ui| {
                        ui.column().w(160).children(|ui| {
                            ui.text(&field.column.name).text_sm().truncate();
                            ui.text(&field.column.declared_type)
                                .text_size(12)
                                .muted()
                                .truncate();
                        });
                        let input = ui
                            .text_input(&mut field.text)
                            .placeholder(&field.placeholder)
                            .aria_label(&field.column.name)
                            .response();
                        if first && ix == 0 {
                            ui.focus_on_open(&input);
                        }
                        if input.changed() {
                            self.error = None;
                        }
                        submitted |= input.submitted();
                    });
                });
            }
        });
        sql_preview(ui, &self.edit().preview());
        if let Some(error) = &self.error {
            ui.alert(error).danger();
        }
        match footer(ui, &tr!("insert.save"), false, self.saving.is_some()) {
            Some(true) => submitted = true,
            Some(false) => return Some(Outcome::Cancelled),
            None => {}
        }
        if submitted {
            self.save(shared);
        }
        None
    }
}

fn placeholder(column: &ColumnInfo, table: &TableInfo) -> String {
    let single_key = table
        .columns
        .iter()
        .filter(|column| column.primary_key > 0)
        .count()
        == 1;
    if let Some(default) = &column.default {
        tr!("insert.default", value = default)
    } else if single_key
        && column.primary_key == 1
        && column.declared_type.eq_ignore_ascii_case("integer")
    {
        tr!("insert.automatic")
    } else if column.not_null {
        tr!("insert.required")
    } else {
        "NULL".into()
    }
}
