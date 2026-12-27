//! A tab for browsing one table or view: its data, structure and SQL.

use anyhow::Result;
use cpui::{IconName, Ui};
use rusqlite::types::Value;

use super::{
    Command, Export, Job, Request, Shared,
    dialog::{Action, Confirm, Dialog},
    edit_dialog::EditDialog,
    grid::{Grid, GridEvent, Menu},
    insert_dialog::InsertDialog,
    row_panel::row_panel,
    schema_dialog::SchemaDialog,
    sql_view, with_reader,
};
use crate::db::{
    CancelToken, Database,
    alter::{Change, NewColumn},
    edit::Edit,
    export::{Format, Source},
    query::{self, Browse, Direction, PAGE_SIZE, Page},
    schema::TableInfo,
    value::{Cell, format_count, quote_identifier},
};
use crate::i18n::{tr, tr_count};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Data,
    Structure,
    Sql,
}

impl Section {
    const ALL: [Section; 3] = [Section::Data, Section::Structure, Section::Sql];

    fn label(self) -> String {
        match self {
            Section::Data => tr!("table.data"),
            Section::Structure => tr!("table.structure"),
            Section::Sql => "SQL".into(),
        }
    }
}

struct Load {
    job: Option<Job<Result<(TableInfo, Page)>>>,
    recount: bool,
    /// A refresh the user did not ask for just now, so it stays out of the way.
    quiet: bool,
}

pub struct TableTab {
    id: u64,
    database: Database,
    name: String,
    /// Loaded with the first page and refreshed on every load.
    info: Option<TableInfo>,
    section: Section,
    browse: Browse,
    page: usize,
    keys: Vec<Vec<Value>>,
    total: Option<u64>,
    /// The rows D1 had to scan for this page.
    rows_read: Option<u64>,
    error: Option<String>,
    show_row: bool,
    panel_width: f32,

    grid: Grid,
    structure: Grid,
    search: String,
    filter: String,

    cancel: CancelToken,
    load: Option<Load>,
    count: Option<Job<Result<u64>>>,
}

impl Drop for TableTab {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl TableTab {
    pub fn new(id: u64, database: Database, name: String, filter: String, shared: &Shared) -> Self {
        let browse = Browse {
            filter: filter.clone(),
            ..Browse::default()
        };
        let mut this = Self {
            id,
            database,
            name,
            info: None,
            section: Section::Data,
            browse,
            page: 0,
            keys: vec![],
            total: None,
            rows_read: None,
            error: None,
            show_row: false,
            panel_width: 300.,
            grid: Grid::default(),
            structure: Grid::default(),
            search: String::new(),
            filter,
            cancel: CancelToken::default(),
            load: None,
            count: None,
        };
        this.refresh(shared);
        this
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The table has a new name now.
    pub fn renamed(&mut self, name: String) {
        self.name = name;
    }

    /// Stops sorting by a column that was renamed or deleted.
    pub fn column_gone(&mut self, column: &str) {
        if matches!(&self.browse.sort, Some((name, _)) if name == column) {
            self.browse.sort = None;
        }
    }

    /// Shows only the rows that match a WHERE expression.
    pub fn show_only(&mut self, filter: String, shared: &Shared) {
        self.section = Section::Data;
        self.search.clear();
        self.filter = filter;
        self.apply_filters(shared);
    }

    fn apply_filters(&mut self, shared: &Shared) {
        self.browse.search = self.search.clone();
        self.browse.filter = self.filter.clone();
        self.page = 0;
        self.refresh(shared);
    }

    pub fn focus_table(&mut self) {
        self.grid.focus();
    }

    pub fn set_database(&mut self, database: Database, shared: &Shared) {
        self.database = database;
        self.refresh(shared);
    }

    /// Updates the texts that are not looked up in every frame.
    pub fn language_changed(&mut self) {
        self.show_structure();
    }

    fn editable(&self) -> bool {
        !self.database.read_only() && self.info.as_ref().is_some_and(TableInfo::is_editable)
    }

    fn is_loading(&self) -> bool {
        self.load.as_ref().is_some_and(|load| !load.quiet)
    }

    fn sort(&mut self, sort: Option<(usize, Direction)>, shared: &Shared) {
        let info = self.info.as_ref();
        self.browse.sort = sort.and_then(|(column, direction)| {
            Some((info?.columns.get(column)?.name.clone(), direction))
        });
        self.go_to(0, shared);
    }

    fn go_to(&mut self, page: usize, shared: &Shared) {
        self.page = page;
        self.start_loading(false, false, shared);
    }

    /// Reloads this page and counts the rows again.
    pub fn refresh(&mut self, shared: &Shared) {
        self.start_loading(true, false, shared);
    }

    /// Reloads this page, but only touches the table if something changed.
    pub fn refresh_quietly(&mut self, shared: &Shared) {
        // Starting again would cancel work that is slower than the interval.
        if self.load.is_none() && self.count.is_none() {
            self.start_loading(true, true, shared);
        }
    }

    pub fn is_refreshing(&self) -> bool {
        self.load.is_some()
    }

    fn start_loading(&mut self, recount: bool, quiet: bool, shared: &Shared) {
        // An unfinished count is cancelled too, so it has to run again.
        let recount = recount || self.total.is_none();
        self.cancel.cancel();
        self.cancel = CancelToken::default();
        self.count = None;
        if !quiet && recount {
            self.total = None;
        }
        let database = self.database.clone();
        let name = self.name.clone();
        let browse = self.browse.clone();
        let page = self.page;
        let cancel = self.cancel.clone();
        // Dropping the previous job drops its result as well.
        let job = shared.run(move || {
            with_reader(&database, &cancel, |session| {
                let info = TableInfo::load(session, &name)?;
                let page = query::load_page(session, &info, &browse, page)?;
                Ok((info, page))
            })
        });
        self.load = Some(Load {
            job: Some(job),
            recount,
            quiet,
        });
    }

    /// Takes over what the background threads have finished.
    pub fn poll(&mut self, shared: &Shared) {
        if let Some(load) = &mut self.load {
            let result = Job::poll(&mut load.job);
            if load.job.is_none() {
                let (recount, quiet) = (load.recount, load.quiet);
                self.load = None;
                if let Some(result) = result {
                    self.loaded(result, recount, quiet, shared);
                }
            }
        }
        if let Some(Ok(total)) = Job::poll(&mut self.count) {
            self.total = Some(total);
            // The last row on this page may just have been deleted.
            let last = last_page(total);
            if self.page > last {
                self.go_to(last, shared);
            }
        }
    }

    fn loaded(
        &mut self,
        result: Result<(TableInfo, Page)>,
        recount: bool,
        quiet: bool,
        shared: &Shared,
    ) {
        let (info, page) = match result {
            Ok(loaded) => loaded,
            Err(error) => {
                self.error = Some(crate::db::message(&error));
                return;
            }
        };
        self.rows_read = page.rows_read;
        let shown = page.rows.len();
        let unchanged = self.error.is_none()
            && self.info.as_ref() == Some(&info)
            && self.keys == page.keys
            && self.grid.rows() == page.rows;
        if quiet && unchanged {
            // Other pages can still have changed.
            if shown == PAGE_SIZE && self.database.remote().is_none() {
                self.start_counting(shared);
            }
            return;
        }
        self.error = None;
        // After an edit, the user stays on the same row.
        let same = |row: usize| {
            let key = page.keys.get(row);
            key.is_some() && key == self.keys.get(row)
        };
        let same_row = self.grid.selected_row().is_some_and(same);
        if !self.grid.selected_rows().into_iter().all(same) {
            self.grid.select_one();
        }
        self.keys = page.keys;
        let columns: Vec<_> = info
            .columns
            .iter()
            .map(|column| column.name.clone())
            .collect();
        if self.info.as_ref() != Some(&info) {
            self.info = Some(info);
            self.show_structure();
        }
        let sort = self.browse.sort.as_ref().and_then(|(name, direction)| {
            let ix = columns.iter().position(|column| column == name)?;
            Some((ix, *direction))
        });
        self.grid.set_sort(sort);
        self.grid.set_data(columns, page.rows);
        if !same_row {
            self.grid.clear_selection();
            if !quiet {
                self.grid.scroll_to_top();
            }
        }
        if !recount {
            return;
        }
        if shown < PAGE_SIZE && (shown > 0 || self.page == 0) {
            // The last page tells how many rows there are.
            self.total = Some((self.page * PAGE_SIZE + shown) as u64);
        } else if self.database.remote().is_none() {
            self.start_counting(shared);
        } else {
            // Counting makes D1 read, and bill, the whole table, so there it
            // waits until the user asks.
            self.total = None;
        }
    }

    fn start_counting(&mut self, shared: &Shared) {
        let Some(info) = self.info.clone() else {
            return;
        };
        let database = self.database.clone();
        let browse = self.browse.clone();
        // The same token: the next load stops this count as well.
        let cancel = self.cancel.clone();
        self.count = Some(shared.run(move || {
            with_reader(&database, &cancel, |session| {
                query::count_rows(session, &info, &browse)
            })
        }));
    }

    fn show_structure(&mut self) {
        let Some(info) = &self.info else {
            return;
        };
        let columns = [
            tr!("structure.column"),
            tr!("structure.type"),
            tr!("structure.required"),
            tr!("structure.default"),
            tr!("structure.primary_key"),
            tr!("structure.notes"),
        ];
        let yes = |value: bool| {
            Cell::Text(if value {
                tr!("common.yes")
            } else {
                String::new()
            })
        };
        let rows = info
            .columns
            .iter()
            .map(|column| {
                vec![
                    Cell::Text(column.name.clone()),
                    Cell::Text(column.declared_type.clone()),
                    yes(column.not_null),
                    Cell::Text(column.default.clone().unwrap_or_default()),
                    yes(column.primary_key > 0),
                    Cell::Text(if column.generated {
                        tr!("structure.generated")
                    } else {
                        String::new()
                    }),
                ]
            })
            .collect();
        self.structure.set_data(columns.to_vec(), rows);
    }

    pub fn edit_cell(&mut self, shared: &mut Shared) {
        let Some((row, column)) = self.grid.selected_cell() else {
            return;
        };
        if !self.editable() {
            // Cells that are cut off can still be read in the row panel.
            self.show_row = true;
            return;
        }
        let (Some(info), Some(key)) = (&self.info, self.keys.get(row)) else {
            return;
        };
        let Some(column_info) = info.columns.get(column) else {
            return;
        };
        if column_info.generated {
            shared.error(&anyhow::anyhow!(tr!(
                "error.generated_column",
                name = column_info.name
            )));
            return;
        }
        let dialog = EditDialog::new(
            self.id,
            self.database.clone(),
            info.clone(),
            key.clone(),
            column_info.clone(),
            &self.grid.rows()[row][column],
        );
        let request = Request::Dialog(Box::new(Dialog::Edit(Box::new(dialog))));
        shared.requests.push(request);
    }

    fn insert_row(&self, shared: &mut Shared) {
        if let Some(info) = self.info.as_ref().filter(|_| self.editable()) {
            let dialog = InsertDialog::new(self.id, self.database.clone(), info);
            shared
                .requests
                .push(Request::Dialog(Box::new(Dialog::Insert(dialog))));
        }
    }

    /// What the selected cell refers to: a table, and the rows of it.
    fn reference(&self) -> Option<(String, String)> {
        let (row, column) = self.grid.selected_cell()?;
        let (info, row) = (self.info.as_ref()?, self.grid.rows().get(row)?);
        let name = &info.columns.get(column)?.name;
        info.foreign_keys.iter().find_map(|key| {
            if !key.columns.contains(name) || key.references.len() != key.columns.len() {
                return None;
            }
            let conditions = key.columns.iter().zip(&key.references).map(|(from, to)| {
                let ix = info
                    .columns
                    .iter()
                    .position(|column| column.name == *from)?;
                Some(format!("{} = {}", quote_identifier(to), row[ix].literal()?))
            });
            let conditions: Vec<_> = conditions.collect::<Option<_>>()?;
            Some((key.table.clone(), conditions.join(" AND ")))
        })
    }

    fn open_reference(&self, shared: &mut Shared) {
        if let Some((table, filter)) = self.reference() {
            shared.requests.push(Request::OpenRows { table, filter });
        }
    }

    fn delete_rows(&self, shared: &mut Shared) {
        if !self.editable() {
            return;
        }
        let rows = self.grid.selected_rows();
        let keys: Vec<_> = rows
            .iter()
            .filter_map(|row| self.keys.get(*row).cloned())
            .collect();
        let Some(info) = self.info.as_ref().filter(|_| !keys.is_empty()) else {
            return;
        };
        let count = keys.len() as u64;
        let Ok(edit) = Edit::delete(info, keys) else {
            return;
        };
        let confirm = Confirm {
            title: tr_count!("table.delete_title", count, table = self.name),
            description: tr!("table.delete_warning"),
            sql: Some(edit.preview()),
            confirm: tr!("table.delete"),
            action: Action::Apply {
                tab: self.id,
                database: self.database.clone(),
                edit: Box::new(edit),
            },
        };
        shared
            .requests
            .push(Request::Dialog(Box::new(Dialog::Confirm(confirm))));
    }

    pub fn export(&self, format: Format, shared: &mut Shared) {
        let Some(info) = &self.info else {
            return;
        };
        let quoted = self.database.remote().is_some();
        let (sql, parameters) = self.browse.select(info, quoted);
        let source = Source {
            sql,
            parameters,
            table: self.name.clone(),
            quoted: quoted.then(|| {
                let columns = info.columns.iter();
                columns.map(|column| column.name.clone()).collect()
            }),
        };
        let database = self.database.clone();
        shared.requests.push(Request::Export(Box::new(Export {
            source,
            format,
            run: Box::new(move |export| export(&database.reader()?)),
        })));
    }

    pub fn show(&mut self, ui: &mut Ui<'_>, shared: &mut Shared) {
        if ui.action(Command::ToggleRowPanel) {
            self.show_row = !self.show_row;
        }
        self.show_toolbar(ui, shared);
        ui.separator();
        if let Some(error) = &self.error {
            ui.column().w_fill().p(8).children(|ui| {
                ui.alert(error).title(tr!("table.load_failed")).danger();
            });
        }
        match self.section {
            Section::Data => self.show_data(ui, shared),
            Section::Structure => self.show_structure_page(ui, shared),
            Section::Sql => {
                let mut sql = self.info.as_ref().map_or("", |info| &info.sql).to_string();
                sql_view(ui, &mut sql);
            }
        }
    }

    fn show_toolbar(&mut self, ui: &mut Ui<'_>, shared: &mut Shared) {
        let bar = ui.row().w_fill().px(8).py(4).gap(6).items_center();
        bar.children(|ui| {
            ui.segmented(&mut self.section).small().children(|tabs| {
                for section in Section::ALL {
                    tabs.item(section, section.label());
                }
            });
            if self.section == Section::Data {
                self.show_filters(ui, shared);
                self.show_data_buttons(ui, shared);
            } else {
                ui.spacer();
            }
            if icon_button(ui, IconName::Refresh, tr!("table.refresh")).clicked() {
                self.refresh(shared);
            }
        });
    }

    fn show_filters(&mut self, ui: &mut Ui<'_>, shared: &Shared) {
        let search = ui
            .text_input(&mut self.search)
            .placeholder(tr!("table.search"))
            .aria_label(tr!("table.search"))
            .small()
            .icon(IconName::Search)
            .clearable()
            .w(200)
            .response();
        let filter = ui
            .text_input(&mut self.filter)
            .placeholder(tr!("table.filter"))
            .aria_label(tr!("table.filter"))
            .small()
            .icon(IconName::Filter)
            .clearable()
            .response();
        let submitted = search.submitted() || filter.submitted();
        // Clearing a box applies at once, without pressing Enter.
        let cleared = (search.changed() && self.search.is_empty())
            || (filter.changed() && self.filter.is_empty());
        let applied = self.browse.search == self.search && self.browse.filter == self.filter;
        if submitted || (cleared && !applied) {
            self.apply_filters(shared);
        }
    }

    fn show_data_buttons(&mut self, ui: &mut Ui<'_>, shared: &mut Shared) {
        let editable = self.editable();
        let selected = !self.grid.selected_rows().is_empty();
        let insert = icon_button(ui, IconName::Plus, tr!("table.insert_row"));
        if insert.disabled(!editable).clicked() {
            self.insert_row(shared);
        }
        let delete = icon_button(ui, IconName::Trash, tr!("table.delete_rows"));
        if delete.disabled(!editable || !selected).clicked() {
            self.delete_rows(shared);
        }
        let export = icon_button(ui, IconName::Download, tr!("table.export"));
        let export = export.disabled(self.info.is_none()).response();
        if let Some(format) = export_menu(ui, &export) {
            self.export(format, shared);
        }
        if icon_button(ui, IconName::PanelRight, tr!("common.row_panel")).clicked() {
            self.show_row = !self.show_row;
        }
    }

    fn show_data(&mut self, ui: &mut Ui<'_>, shared: &mut Shared) {
        let menu = if self.editable() {
            Menu::Edit
        } else {
            Menu::Read
        };
        let empty = if self.browse.is_filtered() {
            tr!("table.no_match")
        } else {
            tr!("table.no_rows")
        };
        let waiting = self.info.is_none() && self.is_loading();
        let reference = self.reference().map(|(table, _)| table);
        self.grid.set_reference(reference);
        let event = ui.column().fill().children(|ui| {
            if waiting {
                ui.column().fill().center().children(|ui| {
                    ui.spinner();
                });
                return None;
            }
            if !self.show_row {
                return self.grid.show(ui, true, menu, &empty);
            }
            let mut event = None;
            let split = ui.resizable(&mut self.panel_width).size_second();
            let split = split.min(200).max(700).first(|ui| {
                event = self.grid.show(ui, true, menu, &empty);
            });
            split.second(|ui| row_panel(ui, &self.grid));
            event
        });
        ui.separator();
        self.show_pager(ui, shared);
        match event {
            Some(GridEvent::Sort(sort)) => self.sort(sort, shared),
            Some(GridEvent::Activate) => self.edit_cell(shared),
            Some(GridEvent::Delete) => self.delete_rows(shared),
            Some(GridEvent::OpenReference) => self.open_reference(shared),
            Some(GridEvent::ToggleRowPanel) => self.show_row = !self.show_row,
            None => {}
        }
    }

    fn show_pager(&mut self, ui: &mut Ui<'_>, shared: &Shared) {
        let shown = self.grid.rows().len();
        let last = self.total.map(last_page);
        let has_next = match last {
            Some(last) => self.page < last,
            None => shown == PAGE_SIZE,
        };
        let bar = ui.row().w_fill().px(8).py(4).gap(4).items_center();
        bar.children(|ui| {
            let counting = self.count.is_some();
            ui.text(page_label(self.page, shown, self.total, counting))
                .text_sm()
                .muted();
            if self.total.is_none()
                && !counting
                && !self.is_loading()
                && ui.button(tr!("table.count")).ghost().small().clicked()
            {
                self.start_counting(shared);
            }
            if let Some(rows) = self.rows_read {
                ui.text(format_args!("· {}", tr_count!("count.read", rows)))
                    .text_sm()
                    .muted();
            }
            if self.is_loading() {
                ui.spinner().size(14);
            }
            ui.spacer();
            let previous = icon_button(ui, IconName::ChevronLeft, tr!("table.previous_page"));
            if previous.disabled(self.page == 0).clicked() {
                self.go_to(self.page - 1, shared);
            }
            ui.text(match last {
                Some(last) => format!(
                    "{} / {}",
                    format_count(self.page as u64 + 1),
                    format_count(last as u64 + 1)
                ),
                None => format_count(self.page as u64 + 1),
            })
            .text_sm()
            .muted();
            let next = icon_button(ui, IconName::ChevronRight, tr!("table.next_page"));
            if next.disabled(!has_next).clicked() {
                self.go_to(self.page + 1, shared);
            }
        });
    }

    /// The buttons that change the table itself.
    fn show_structure_buttons(&self, ui: &mut Ui<'_>, shared: &mut Shared) {
        let Some(info) = self.info.as_ref().filter(|_| self.editable()) else {
            return;
        };
        let table = || self.name.clone();
        let column = self.structure.selected_row();
        let column = column.and_then(|row| Some(info.columns.get(row)?.name.clone()));
        let mut form = None;
        let mut confirm = None;
        let bar = ui.row().w_fill().px(8).py(4).gap(4).items_center();
        bar.children(|ui| {
            let add = ui.button(tr!("schema.add_column")).ghost().small();
            if add.icon(IconName::Plus).clicked() {
                form = Some(Change::AddColumn {
                    table: table(),
                    column: NewColumn::new("", "TEXT"),
                });
            }
            let rename = ui.button(tr!("schema.rename_column")).ghost().small();
            let rename = rename.icon(IconName::Edit).disabled(column.is_none());
            if let (true, Some(column)) = (rename.clicked(), &column) {
                form = Some(Change::RenameColumn {
                    table: table(),
                    column: column.clone(),
                    name: column.clone(),
                });
            }
            let delete = ui.button(tr!("schema.delete_column")).ghost().small();
            let delete = delete.icon(IconName::Trash).disabled(column.is_none());
            if let (true, Some(column)) = (delete.clicked(), &column) {
                let title = tr!("schema.delete_column_title", name = column);
                let change = Change::DropColumn {
                    table: table(),
                    column: column.clone(),
                };
                confirm = Some((title, tr!("risk.drop_column"), change));
            }
            ui.spacer();
            let rename = icon_button(ui, IconName::Edit, tr!("schema.rename_table"));
            if rename.clicked() {
                form = Some(Change::RenameTable {
                    table: table(),
                    name: table(),
                });
            }
            let delete = icon_button(ui, IconName::Trash, tr!("schema.delete_table"));
            if delete.clicked() {
                let title = tr!("schema.delete_table_title", name = self.name);
                let change = Change::DropTable { table: table() };
                confirm = Some((title, tr!("risk.drop_object"), change));
            }
        });
        ui.separator();
        let database = self.database.clone();
        let dialog = if let Some(change) = form {
            Dialog::Schema(Box::new(SchemaDialog::new(database, change)))
        } else if let Some((title, description, change)) = confirm {
            Dialog::Confirm(Confirm {
                title,
                description,
                sql: Some(change.sql()),
                confirm: tr!("table.delete"),
                action: Action::Alter { database, change },
            })
        } else {
            return;
        };
        shared.requests.push(Request::Dialog(Box::new(dialog)));
    }

    fn show_structure_page(&mut self, ui: &mut Ui<'_>, shared: &mut Shared) {
        self.show_structure_buttons(ui, shared);
        ui.column().fill().children(|ui| {
            self.structure
                .show(ui, false, Menu::None, &tr!("table.no_columns"));
        });
        ui.separator();
        let info = self.info.as_ref();
        let indexes: Vec<_> = info
            .iter()
            .flat_map(|info| &info.indexes)
            .map(|index| {
                format!(
                    "{} ({}){}",
                    index.name,
                    index.columns.join(", "),
                    if index.unique { " UNIQUE" } else { "" }
                )
            })
            .collect();
        let foreign_keys: Vec<_> = info
            .iter()
            .flat_map(|info| &info.foreign_keys)
            .map(|key| {
                let references = if key.references.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", key.references.join(", "))
                };
                format!(
                    "{} → {}{references}  ON UPDATE {}  ON DELETE {}",
                    key.columns.join(", "),
                    key.table,
                    key.on_update,
                    key.on_delete
                )
            })
            .collect();
        ui.scroll().w_fill().h(200).p(12).gap(16).children(|ui| {
            for (title, empty, lines) in [
                (
                    tr!("structure.indexes"),
                    tr!("structure.no_indexes"),
                    indexes,
                ),
                (
                    tr!("structure.relations"),
                    tr!("structure.no_relations"),
                    foreign_keys,
                ),
            ] {
                ui.column().w_fill().gap(4).children(|ui| {
                    ui.text(title).text_sm().font_semibold();
                    if lines.is_empty() {
                        ui.text(empty).text_sm().muted();
                    }
                    for line in &lines {
                        ui.text(line).w_fill().text_sm().mono().selectable();
                    }
                });
            }
        });
    }
}

/// A small button that only shows an icon. Its name is in the tooltip.
pub fn icon_button<'u, 'a>(
    ui: &'u mut Ui<'a>,
    icon: IconName,
    name: String,
) -> cpui::Element<'u, 'a, cpui::Button> {
    ui.button(&name)
        .icon(icon)
        .icon_only()
        .ghost()
        .small()
        .tooltip(name)
}

pub fn export_menu(ui: &mut Ui<'_>, trigger: &cpui::Response) -> Option<Format> {
    let mut chosen = None;
    ui.dropdown_menu(trigger).children(|ui| {
        for format in Format::ALL {
            let label = tr!("common.export_to", format = format.label());
            if ui.menu_item(label).clicked() {
                chosen = Some(format);
            }
        }
    });
    chosen
}

fn last_page(total: u64) -> usize {
    (total as usize).saturating_sub(1) / PAGE_SIZE
}

fn page_label(page: usize, shown: usize, total: Option<u64>, counting: bool) -> String {
    let first = (page * PAGE_SIZE) as u64;
    let range = match shown {
        0 => "0".to_string(),
        shown => format!(
            "{}–{}",
            format_count(first + 1),
            format_count(first + shown as u64)
        ),
    };
    match total {
        Some(total) => tr!(
            "table.range",
            range = range,
            total = tr_count!("count.rows", total)
        ),
        None if counting => tr!("table.range_counting", range = range),
        None => range,
    }
}

#[cfg(test)]
impl TableTab {
    pub fn grid(&mut self) -> &mut Grid {
        &mut self.grid
    }

    pub fn structure(&self) -> &Grid {
        &self.structure
    }

    pub fn is_busy(&self) -> bool {
        self.load.is_some() || self.count.is_some()
    }

    pub fn total(&self) -> Option<u64> {
        self.total
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_the_visible_range() {
        assert_eq!(page_label(0, 0, Some(0), false), "0 of 0 rows");
        assert_eq!(
            page_label(1, 500, Some(1200), false),
            "501–1,000 of 1,200 rows"
        );
        assert_eq!(page_label(0, 500, None, true), "1–500, counting rows…");
        assert_eq!(page_label(0, 500, None, false), "1–500");
        assert_eq!(last_page(0), 0);
        assert_eq!(last_page(500), 0);
        assert_eq!(last_page(501), 1);
    }
}
