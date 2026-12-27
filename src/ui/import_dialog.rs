//! The dialog that brings a CSV file into a table.

use std::path::PathBuf;

use anyhow::Result;
use cpui::Ui;

use super::{
    Job, Shared,
    dialog::{Outcome, footer},
};
use crate::db::{
    Database,
    alter::KINDS,
    import::{Contents, CsvFile, DELIMITERS, Import},
    schema::TableInfo,
};
use crate::i18n::{tr, tr_count};

/// The rows that were added to a table.
pub struct Imported {
    pub table: String,
    pub rows: u64,
}

pub type ImportJob = Job<Result<Imported>>;

pub struct ImportDialog {
    database: Database,
    path: PathBuf,
    tables: Vec<String>,
    delimiter: u8,
    header: bool,
    reading: Option<Job<Result<Contents>>>,
    contents: Option<Contents>,
    /// `None` creates a new table.
    target: Option<String>,
    new_name: String,
    /// The columns of the existing table that was chosen.
    existing: Vec<String>,
    loading: Option<Job<Result<TableInfo>>>,
    /// The column of the existing table for each column of the file.
    mapping: Vec<Option<String>>,
    empty_as_null: bool,
    error: Option<String>,
    importing: Option<ImportJob>,
}

impl ImportDialog {
    pub fn new(database: Database, path: PathBuf, tables: Vec<String>, shared: &Shared) -> Self {
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        let new_name = free_name(&name, &tables);
        let file = path.clone();
        let reading = shared.run(move || CsvFile::detect(&file)?.read());
        Self {
            database,
            path,
            tables,
            delimiter: b',',
            header: true,
            reading: Some(reading),
            contents: None,
            target: None,
            new_name,
            existing: vec![],
            loading: None,
            mapping: vec![],
            empty_as_null: true,
            error: None,
            importing: None,
        }
    }

    pub fn title(&self) -> String {
        let name = self.path.file_name().unwrap_or_default();
        tr!("import.title", name = name.display())
    }

    /// An import that has started goes on without the dialog.
    pub fn cancel(&mut self) -> Outcome {
        match self.importing.take() {
            Some(job) => Outcome::Importing(job),
            None => Outcome::Done,
        }
    }

    fn poll(&mut self) -> Option<Outcome> {
        match Job::poll(&mut self.reading) {
            Some(Ok(contents)) => {
                self.delimiter = contents.file.delimiter;
                self.header = contents.file.header;
                self.contents = Some(contents);
                self.map_columns();
            }
            Some(Err(error)) => {
                self.contents = None;
                self.error = Some(crate::db::message(&error));
            }
            None => {}
        }
        match Job::poll(&mut self.loading) {
            Some(Ok(info)) => {
                let columns = info.columns.into_iter().filter(|column| !column.generated);
                self.existing = columns.map(|column| column.name).collect();
                self.map_columns();
            }
            Some(Err(error)) => self.error = Some(crate::db::message(&error)),
            None => {}
        }
        match Job::poll(&mut self.importing) {
            Some(Ok(imported)) => return Some(Outcome::Imported(imported)),
            Some(Err(error)) => self.error = Some(crate::db::message(&error)),
            None => {}
        }
        None
    }

    /// Reads the file again after the user corrected how.
    fn read_again(&mut self, shared: &Shared) {
        let file = CsvFile {
            path: self.path.clone(),
            delimiter: self.delimiter,
            header: self.header,
        };
        self.error = None;
        self.reading = Some(shared.run(move || file.read()));
    }

    fn load_target(&mut self, shared: &Shared) {
        self.error = None;
        self.existing.clear();
        self.mapping.clear();
        self.loading = self.target.clone().map(|name| {
            let database = self.database.clone();
            shared.run(move || TableInfo::load(&database.reader()?, &name))
        });
    }

    /// Finds the column with the same name for each column of the file. Without
    /// names, their order has to do.
    fn map_columns(&mut self) {
        let Some(contents) = &self.contents else {
            return;
        };
        let columns = contents.columns.iter().enumerate();
        let find = |(ix, name): (usize, &str)| {
            if !self.header {
                return self.existing.get(ix).cloned();
            }
            let mut existing = self.existing.iter();
            existing.find(|it| it.eq_ignore_ascii_case(name)).cloned()
        };
        self.mapping = columns
            .map(|(ix, column)| find((ix, &column.name)))
            .collect();
    }

    fn import(&mut self, shared: &Shared) {
        let Some(contents) = &self.contents else {
            return;
        };
        if self.importing.is_some() || self.reading.is_some() || self.loading.is_some() {
            return;
        }
        let columns = &contents.columns;
        let import = match &self.target {
            Some(table) => Import {
                file: contents.file.clone(),
                table: table.clone(),
                create: None,
                targets: self.mapping.clone(),
                empty_as_null: self.empty_as_null,
            },
            None => Import {
                file: contents.file.clone(),
                table: self.new_name.trim().to_owned(),
                create: Some(columns.clone()),
                targets: columns
                    .iter()
                    .map(|column| Some(column.name.trim().to_owned()))
                    .collect(),
                empty_as_null: self.empty_as_null,
            },
        };
        self.error = None;
        let database = self.database.clone();
        self.importing = Some(shared.run(move || {
            let rows = import.run(&mut database.connect()?)?;
            let table = import.table;
            Ok(Imported { table, rows })
        }));
    }

    pub fn show(&mut self, ui: &mut Ui<'_>, shared: &Shared) -> Option<Outcome> {
        if let Some(outcome) = self.poll() {
            return Some(outcome);
        }
        self.show_format(ui, shared);
        self.show_target(ui, shared);
        self.show_columns(ui);
        if self.contents.is_some() {
            ui.checkbox(&mut self.empty_as_null, tr!("import.empty_as_null"));
        }
        if let Some(error) = &self.error {
            ui.alert(error).danger();
        }
        let confirm = match &self.contents {
            Some(contents) => tr_count!("import.confirm", contents.rows),
            None => tr!("import.wait"),
        };
        let busy = self.importing.is_some() || self.reading.is_some();
        match footer(ui, &confirm, false, busy) {
            Some(false) => return Some(self.cancel()),
            Some(true) => self.import(shared),
            None => {}
        }
        None
    }

    fn show_format(&mut self, ui: &mut Ui<'_>, shared: &Shared) {
        let before = (self.delimiter, self.header);
        ui.row().w_fill().gap(12).items_center().children(|ui| {
            ui.text(tr!("import.delimiter")).text_sm();
            let delimiters = DELIMITERS.map(|delimiter| {
                let label = match delimiter {
                    b'\t' => tr!("import.tab"),
                    other => char::from(other).to_string(),
                };
                (delimiter, label)
            });
            ui.select(&mut self.delimiter, &delimiters)
                .w(90)
                .aria_label(tr!("import.delimiter"));
            ui.checkbox(&mut self.header, tr!("import.header"));
        });
        if before != (self.delimiter, self.header) {
            self.read_again(shared);
        }
    }

    fn show_target(&mut self, ui: &mut Ui<'_>, shared: &Shared) {
        let before = self.target.clone();
        ui.row().w_fill().gap(12).items_center().children(|ui| {
            let mut tables = vec![(None, tr!("schema.create_title"))];
            let existing = self.tables.iter();
            tables.extend(existing.map(|name| (Some(name.clone()), name.clone())));
            ui.select(&mut self.target, &tables)
                .w(200)
                .aria_label(tr!("import.target"));
            if self.target.is_none() {
                ui.text_input(&mut self.new_name)
                    .placeholder(tr!("schema.table_name"))
                    .aria_label(tr!("schema.table_name"));
            }
        });
        if before != self.target {
            self.load_target(shared);
        }
    }

    /// One line for each column of the file: its first cells, and where it goes.
    fn show_columns(&mut self, ui: &mut Ui<'_>) {
        let Some(contents) = &mut self.contents else {
            return;
        };
        let kinds = KINDS.map(|kind| (kind, kind));
        let mut existing = vec![(None, tr!("import.skip"))];
        let names = self.existing.iter();
        existing.extend(names.map(|name| (Some(name.clone()), name.clone())));
        let height = (contents.columns.len() as f32 * 40. - 8.).min(280.);
        let sample = &contents.sample;
        ui.scroll().w_fill().h(height).gap(8).children(|ui| {
            for (ix, column) in contents.columns.iter_mut().enumerate() {
                ui.key(ix, |ui| {
                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                        if self.target.is_none() {
                            ui.text_input(&mut column.name)
                                .w(150)
                                .aria_label(tr!("schema.column_name"));
                        } else {
                            ui.text(&column.name).w(150).truncate();
                        }
                        let cells = sample.iter().filter_map(|row| row.get(ix));
                        let cells = cells.filter(|cell| !cell.trim().is_empty());
                        let cells: Vec<_> = cells.map(|cell| one_line(cell)).collect();
                        ui.text(cells.join(" · "))
                            .w_fill()
                            .text_sm()
                            .muted()
                            .truncate();
                        if self.target.is_none() {
                            ui.select(&mut column.kind, &kinds)
                                .w(116)
                                .aria_label(tr!("structure.type"));
                        } else if let Some(target) = self.mapping.get_mut(ix) {
                            ui.select(target, &existing)
                                .w(150)
                                .aria_label(tr!("structure.column"));
                        }
                    });
                });
            }
        });
    }
}

fn one_line(text: &str) -> String {
    const MAX_CHARS: usize = 40;
    let line: String = text.chars().take(MAX_CHARS).collect();
    line.replace(['\r', '\n'], " ")
}

/// A name for the new table that is not taken yet.
fn free_name(name: &str, tables: &[String]) -> String {
    let is_taken = |name: &str| tables.iter().any(|table| table.eq_ignore_ascii_case(name));
    let mut free = name.to_owned();
    let mut number = 2;
    while is_taken(&free) {
        free = format!("{name}_{number}");
        number += 1;
    }
    free
}
