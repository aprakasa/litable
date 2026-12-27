//! The main window: sidebar, tabs and the life cycle of the open database.

use std::{
    fmt::Display,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result};
use cpui::{Appearance, FileDialog, FileDialogOutcome, IconName, Ui, Window};

use super::{
    Command, Export, Job, Request, Shared,
    d1_dialog::D1Dialog,
    dialog::{Action, Confirm, Dialog, Outcome},
    help_dialog::AboutDialog,
    import_dialog::{ImportDialog, ImportJob, Imported},
    pick_dialog::PickDialog,
    query_tab::QueryTab,
    schema_dialog::SchemaDialog,
    sidebar::{Sidebar, SidebarEvent},
    sql_view, start_directory,
    table_tab::{TableTab, icon_button},
};
use crate::i18n::{self, Language, tr, tr_count};
use crate::{
    db::{
        ChangeWatch, Database,
        alter::Change,
        d1::{Address, Remote},
        export,
        local_d1::{self, LocalD1},
        schema::{ObjectKind, Schema, SchemaObject},
        value::{format_bytes, quote_identifier},
    },
    secrets,
    settings::Settings,
    updates,
};

/// The file name comes first, because a long path gets cut off.
fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

fn is_csv(path: &Path) -> bool {
    let extension = path.extension().unwrap_or_default();
    extension.eq_ignore_ascii_case("csv") || extension.eq_ignore_ascii_case("tsv")
}

fn recent_name(settings: &Settings, path: &Path) -> String {
    let label = settings.label(path).cloned();
    label.unwrap_or_else(|| file_name(path))
}

fn folder(path: &Path) -> String {
    // The files of a local D1 database are deep inside its project.
    let folder = match local_d1::project(path) {
        project if project == path => path.parent().unwrap_or(path),
        project => project,
    };
    folder.display().to_string()
}

enum TabView {
    Table(Box<TableTab>),
    Query(Box<QueryTab>),
    /// The SQL that created an index or trigger.
    Definition(String),
}

struct WorkspaceTab {
    id: u64,
    title: String,
    /// `None` for queries.
    kind: Option<ObjectKind>,
    view: TabView,
}

/// How often the open table can be refreshed, in seconds.
const REFRESH_INTERVALS: [u64; 4] = [5, 10, 30, 60];
/// The automatic refresh reads D1 at least this often, in seconds, even when
/// nothing seems to have changed.
const FULL_REFRESH: u64 = 60;

/// Neither files nor D1 report changes made elsewhere, so this looks for them
/// regularly: in the list of tables and in the table that is open. Queries
/// are not repeated.
struct AutoRefresh {
    seconds: u64,
    watch: Option<ChangeWatch>,
    since_read: u64,
    read_tab: Option<u64>,
    step: Step,
}

enum Step {
    Wait(Instant),
    /// Looks whether anything has changed.
    Look(Option<Job<(ChangeWatch, bool)>>),
    ReadSchema(Option<Job<Result<Schema>>>),
    /// Waits for this tab.
    ReadTable(u64),
    /// Last, because reading can move the count of changes as well.
    Watch(Option<Job<Option<ChangeWatch>>>),
}

type Opening = Job<Result<(Database, Schema)>>;

pub struct Workspace {
    shared: Shared,
    database: Option<Database>,
    file_size: Option<u64>,
    schema: Schema,
    sidebar: Sidebar,
    sidebar_width: f32,
    tabs: Vec<WorkspaceTab>,
    active: usize,
    next_id: u64,
    opening: Option<Opening>,
    searching: Option<Job<(PathBuf, Vec<LocalD1>)>>,
    /// Removed from the recent list if opening it fails.
    forget: Option<PathBuf>,
    schema_job: Option<Job<Result<Schema>>>,
    /// Off for every newly opened database, because Cloudflare bills it.
    refresh: Option<AutoRefresh>,
    dialog: Option<(u64, Box<Dialog>)>,
    /// A change that was confirmed, and the tab it belongs to.
    applying: Option<(u64, Option<Job<Result<()>>>)>,
    /// An import whose dialog was closed.
    importing: Option<ImportJob>,
    /// A change of a table that was confirmed.
    altering: Option<Job<(Change, Result<()>)>>,
    /// The name of a table to open once the schema has been read.
    open_next: Option<String>,
    /// An export that waits for a file location.
    export: Option<Box<Export>>,
    exporting: Option<Job<Result<String>>>,
    title_changed: bool,
    /// Whether the first frame was drawn.
    started: bool,
    updating: Option<Job<Result<Option<String>>>>,
}

impl Workspace {
    pub fn new(settings: Settings) -> Self {
        Self {
            shared: Shared::new(settings),
            database: None,
            file_size: None,
            schema: Schema::default(),
            sidebar: Sidebar::default(),
            sidebar_width: 240.,
            tabs: vec![],
            active: 0,
            next_id: 0,
            opening: None,
            searching: None,
            forget: None,
            schema_job: None,
            refresh: None,
            dialog: None,
            applying: None,
            importing: None,
            altering: None,
            open_next: None,
            export: None,
            exporting: None,
            title_changed: false,
            started: false,
            updating: None,
        }
    }

    // --- Opening databases ---

    fn prompt_open(&self, ui: &mut Ui<'_>) {
        let dialog = FileDialog::open_file()
            .title(tr!("workspace.open"))
            .directory(start_directory(self.database.as_ref()));
        ui.show_file_dialog("open", dialog);
    }

    fn prompt_create(&self, ui: &mut Ui<'_>) {
        let dialog = FileDialog::save_file()
            .title(tr!("workspace.create"))
            .directory(start_directory(self.database.as_ref()))
            .file_name("database.db");
        ui.show_file_dialog("create", dialog);
    }

    /// Opens a file, or looks for local D1 databases in a folder.
    pub fn open_path(&mut self, path: PathBuf) {
        if path.is_dir() {
            self.find_local_d1(path);
            return;
        }
        let label = self.shared.settings.label(&path).cloned();
        self.open_file(path, label);
    }

    fn open_file(&mut self, path: PathBuf, label: Option<String>) {
        let missing = (!path.exists()).then(|| path.clone());
        let open = move || {
            let label = local_d1::name_of(&path).or(label);
            Ok(Database::open(path, false)?.with_label(label))
        };
        self.open_with(open, missing);
    }

    fn prompt_local_d1(&self, ui: &mut Ui<'_>) {
        let dialog = FileDialog::open_folder()
            .title(tr!("local_d1.folder"))
            .directory(start_directory(self.database.as_ref()));
        ui.show_file_dialog("local-d1", dialog);
    }

    fn find_local_d1(&mut self, folder: PathBuf) {
        let job = self.shared.run(move || {
            let databases = local_d1::find(&folder);
            (folder, databases)
        });
        self.searching = Some(job);
    }

    fn found_local_d1(&mut self, folder: &Path, mut databases: Vec<LocalD1>) {
        match databases.len() {
            0 => {
                let folder = folder.display();
                let error = anyhow::anyhow!(tr!("local_d1.none", folder = folder));
                self.shared.error(&error);
            }
            1 => {
                let database = databases.remove(0);
                self.open_file(database.path, database.name);
            }
            _ => {
                let dialog = Dialog::PickLocalD1(PickDialog { databases });
                let request = Request::Dialog(Box::new(dialog));
                self.shared.requests.push(request);
            }
        }
    }

    fn prompt_d1(&mut self) {
        let dialog = Dialog::D1(D1Dialog::new(&self.shared));
        self.shared.requests.push(Request::Dialog(Box::new(dialog)));
    }

    /// Opens a D1 database from the recent list with the saved token.
    fn open_d1(&mut self, address: Address) {
        let open = move || {
            let token = secrets::load(&address.account)?.with_context(|| tr!("d1.no_token"))?;
            Ok(Database::d1(Remote { address, token }))
        };
        self.open_with(open, None);
    }

    /// `forget` is removed from the recent list if this fails.
    fn open_with(
        &mut self,
        open: impl FnOnce() -> Result<Database> + Send + 'static,
        forget: Option<PathBuf>,
    ) {
        if self.opening.is_some() {
            return;
        }
        if self.is_busy() {
            self.shared.error(&anyhow::anyhow!(tr!("error.busy_open")));
            return;
        }
        self.forget = forget;
        self.opening = Some(self.shared.run(move || {
            let database = open()?;
            let schema = Schema::load(&database.reader()?)?;
            Ok((database, schema))
        }));
    }

    /// Closes everything that belongs to the open database.
    fn clear_tabs(&mut self) {
        self.remember_drafts();
        self.tabs.clear();
        self.active = 0;
        self.refresh = None;
        self.schema_job = None;
        self.sidebar.clear_selection();
        self.title_changed = true;
    }

    /// Goes back to the welcome screen, after asking if that would stop a query.
    fn close_database(&mut self) {
        let Some(database) = &self.database else {
            return;
        };
        if self.is_busy() {
            let title = tr!("workspace.close_title", name = database.name());
            self.confirm_busy(title, Action::CloseDatabase);
        } else {
            self.remove_database();
        }
    }

    fn remove_database(&mut self) {
        self.clear_tabs();
        self.database = None;
        self.set_schema(Schema::default());
    }

    fn opened(&mut self, database: Database, schema: Schema) {
        self.clear_tabs();
        self.shared.settings.update(|settings| {
            if let Some(path) = database.path() {
                settings.remember_database(path, database.label());
            }
            if let Some(remote) = database.remote() {
                settings.remember_d1(&remote.address);
            }
        });
        self.database = Some(database);
        self.set_schema(schema);
    }

    fn set_schema(&mut self, schema: Schema) {
        self.file_size = self
            .database
            .as_ref()
            .and_then(|database| std::fs::metadata(database.path()?).ok())
            .map(|metadata| metadata.len());
        self.sidebar.set_schema(&schema);
        self.schema = schema;
    }

    fn load_schema(&self) -> Option<Job<Result<Schema>>> {
        let database = self.database.clone()?;
        let job = move || Schema::load(&database.reader()?);
        Some(self.shared.run(job))
    }

    fn refresh(&mut self) {
        self.schema_job = self.load_schema();
        self.refresh_tables(None);
    }

    fn refresh_tables(&mut self, except: Option<u64>) {
        for tab in &mut self.tabs {
            if let TabView::Table(table) = &mut tab.view
                && Some(tab.id) != except
            {
                table.refresh(&self.shared);
            }
        }
    }

    fn data_changed(&mut self, source: u64) {
        self.schema_job = self.load_schema();
        self.refresh_tables(Some(source));
    }

    pub fn toggle_read_only(&mut self) {
        let Some(database) = &self.database else {
            return;
        };
        if self.is_busy() {
            self.shared.error(&anyhow::anyhow!(tr!("error.busy_mode")));
            return;
        }
        let database = database.with_read_only(!database.read_only());
        for tab in &mut self.tabs {
            match &mut tab.view {
                TabView::Table(table) => table.set_database(database.clone(), &self.shared),
                TabView::Query(query) => query.set_database(database.clone()),
                TabView::Definition(_) => {}
            }
        }
        self.database = Some(database);
    }

    pub fn set_language(&mut self, language: Language) {
        i18n::set_current(language);
        self.shared
            .settings
            .update(|settings| settings.language = language);
        for tab in &mut self.tabs {
            if let TabView::Table(table) = &mut tab.view {
                table.language_changed();
            }
        }
    }

    // --- Automatic refresh ---

    pub fn set_auto_refresh(&mut self, seconds: Option<u64>) {
        self.refresh = seconds.map(|seconds| AutoRefresh {
            seconds,
            watch: None,
            since_read: 0,
            read_tab: None,
            step: Step::Wait(Instant::now()),
        });
    }

    fn poll_auto_refresh(&mut self, ui: &mut Ui<'_>) {
        let Some(mut refresh) = self.refresh.take() else {
            return;
        };
        while let Some(step) = self.next_step(&mut refresh) {
            match step {
                Ok(step) => refresh.step = step,
                // Trying again would only repeat the message.
                Err(error) => {
                    self.shared.error(&error.context(tr!("refresh.stopped")));
                    return;
                }
            }
        }
        if let Step::Wait(until) = refresh.step {
            ui.request_repaint_after(until.saturating_duration_since(Instant::now()));
        }
        self.refresh = Some(refresh);
    }

    /// Returns `None` as long as the current step is not finished.
    fn next_step(&mut self, refresh: &mut AutoRefresh) -> Option<Result<Step>> {
        let pause = Duration::from_secs(refresh.seconds);
        let tab = self.tabs.get(self.active).map(|tab| tab.id);
        let step = match &mut refresh.step {
            Step::Wait(until) => {
                if Instant::now() < *until {
                    return None;
                }
                refresh.since_read += refresh.seconds;
                // A dialog may be about to change the row it was opened for.
                match self.database.clone().filter(|_| self.dialog.is_none()) {
                    None => Step::Wait(Instant::now() + pause),
                    Some(database) => {
                        let recent = refresh.since_read < FULL_REFRESH && tab == refresh.read_tab;
                        match refresh.watch.take().filter(|_| recent) {
                            Some(mut watch) => Step::Look(Some(self.shared.run(move || {
                                let changed = match database.reader() {
                                    Ok(session) => watch.changed(&session),
                                    Err(_) => true,
                                };
                                (watch, changed)
                            }))),
                            None => Step::ReadSchema(self.load_schema()),
                        }
                    }
                }
            }
            Step::Look(job) => match Job::poll(job) {
                Some((watch, false)) => {
                    refresh.watch = Some(watch);
                    Step::Wait(Instant::now() + pause)
                }
                None if job.is_some() => return None,
                _ => Step::ReadSchema(self.load_schema()),
            },
            Step::ReadSchema(job) => match Job::poll(job) {
                Some(Ok(schema)) => {
                    if self.schema != schema {
                        self.set_schema(schema);
                    }
                    refresh.read_tab = tab;
                    let active = self.tabs.get_mut(self.active);
                    if let Some(TabView::Table(table)) = active.map(|tab| &mut tab.view) {
                        table.refresh_quietly(&self.shared);
                    }
                    Step::ReadTable(tab.unwrap_or_default())
                }
                Some(Err(error)) => return Some(Err(error)),
                None if job.is_some() => return None,
                None => Step::Wait(Instant::now() + pause),
            },
            Step::ReadTable(id) => {
                let waiting = self.tabs.iter().any(|tab| {
                    tab.id == *id
                        && matches!(&tab.view, TabView::Table(table) if table.is_refreshing())
                });
                if waiting {
                    return None;
                }
                let database = self.database.clone()?;
                Step::Watch(Some(
                    self.shared
                        .run(move || ChangeWatch::start(&database.reader().ok()?)),
                ))
            }
            Step::Watch(job) => match Job::poll(job) {
                None if job.is_some() => return None,
                watch => {
                    refresh.watch = watch.flatten();
                    refresh.since_read = 0;
                    Step::Wait(Instant::now() + pause)
                }
            },
        };
        Some(Ok(step))
    }

    // --- Changing tables ---

    fn prompt_new_table(&mut self) {
        if let Some(database) = self.database.clone() {
            let dialog = Box::new(SchemaDialog::create_table(database));
            let request = Request::Dialog(Box::new(Dialog::Schema(dialog)));
            self.shared.requests.push(request);
        }
    }

    pub fn import_csv(&mut self, path: PathBuf) {
        let Some(database) = self.database.clone() else {
            let error = anyhow::anyhow!(tr!("import.no_database"));
            self.shared.error(&error);
            return;
        };
        if database.read_only() {
            self.shared.error(&anyhow::anyhow!(tr!("import.locked")));
            return;
        }
        let tables = self.schema.of_kind(ObjectKind::Table);
        let tables = tables.map(|table| table.name.clone()).collect();
        let dialog = ImportDialog::new(database, path, tables, &self.shared);
        let request = Request::Dialog(Box::new(Dialog::Import(Box::new(dialog))));
        self.shared.requests.push(request);
    }

    fn imported(&mut self, Imported { table, rows }: Imported) {
        let message = tr_count!("import.done", rows, table = table);
        self.shared.success(message);
        self.open_next = Some(table);
        self.refresh();
    }

    /// Follows a change of a table that has just been made.
    fn altered(&mut self, change: Change) {
        let tab_of = |tabs: &[WorkspaceTab], table: &str| {
            tabs.iter()
                .position(|tab| tab.kind == Some(ObjectKind::Table) && tab.title == *table)
        };
        match change {
            Change::CreateTable { table, .. } => {
                self.open_next = Some(table.trim().to_owned());
            }
            Change::DropTable { table } => {
                if let Some(ix) = tab_of(&self.tabs, &table) {
                    self.remove_tab(self.tabs[ix].id);
                }
                self.sidebar.clear_selection();
            }
            Change::RenameTable { table, name } => {
                let name = name.trim();
                if let Some(ix) = tab_of(&self.tabs, &table) {
                    let tab = &mut self.tabs[ix];
                    name.clone_into(&mut tab.title);
                    if let TabView::Table(table) = &mut tab.view {
                        table.renamed(name.to_owned());
                    }
                }
                self.sidebar.select(name);
            }
            Change::RenameColumn { table, column, .. } | Change::DropColumn { table, column } => {
                if let Some(ix) = tab_of(&self.tabs, &table)
                    && let TabView::Table(table) = &mut self.tabs[ix].view
                {
                    table.column_gone(&column);
                }
            }
            Change::AddColumn { .. } => {}
        }
        self.refresh();
    }

    /// Opens a table that was created just now, once it is in the list.
    fn open_new_table(&mut self) {
        let Some(name) = self.open_next.take() else {
            return;
        };
        let mut tables = self.schema.of_kind(ObjectKind::Table);
        if let Some(object) = tables.find(|object| object.name == name).cloned() {
            drop(tables);
            self.sidebar.select(&name);
            self.open_object(object, None);
        }
    }

    // --- Tabs ---

    /// Shows matching rows of another table in its tab.
    fn open_rows(&mut self, table: &str, filter: String) {
        // A foreign key may write the name in another case.
        let object = self
            .schema
            .of_kind(ObjectKind::Table)
            .find(|object| object.name.eq_ignore_ascii_case(table))
            .cloned();
        let Some(object) = object else {
            let error = anyhow::anyhow!(tr!("error.table_gone", name = table));
            self.shared.error(&error);
            return;
        };
        self.sidebar.select(&object.name);
        self.open_object(object, Some(filter));
    }

    /// `filter` replaces the one of a tab that is already open.
    fn open_object(&mut self, object: SchemaObject, filter: Option<String>) {
        let Some(database) = self.database.clone() else {
            return;
        };
        // Object names are unique, so the same kind and title mean the same object.
        let existing = self
            .tabs
            .iter()
            .position(|tab| tab.kind == Some(object.kind) && tab.title == object.name);
        if let Some(ix) = existing {
            self.activate(ix);
            if let (Some(filter), TabView::Table(table)) = (filter, &mut self.tabs[ix].view) {
                table.show_only(filter, &self.shared);
            }
            return;
        }
        let title = object.name.clone();
        let view = if object.kind.has_rows() {
            let id = self.next_id;
            let table = TableTab::new(
                id,
                database,
                object.name,
                filter.unwrap_or_default(),
                &self.shared,
            );
            TabView::Table(Box::new(table))
        } else {
            TabView::Definition(object.sql)
        };
        self.add_tab(title, Some(object.kind), view);
    }

    pub fn new_query(&mut self, text: String) {
        let Some(database) = self.database.clone() else {
            return;
        };
        let query = QueryTab::new(self.next_id, database, text);
        let title = self.free_query_title();
        self.add_tab(title, None, TabView::Query(Box::new(query)));
    }

    /// Takes the lowest number that no open query has, so closed ones are used again.
    fn free_query_title(&self) -> String {
        let mut number = 1;
        loop {
            let title = tr!("workspace.query_title", number = number);
            let mut queries = self.tabs.iter().filter(|tab| tab.kind.is_none());
            if !queries.any(|tab| tab.title == title) {
                return title;
            }
            number += 1;
        }
    }

    /// A new query that starts with a SELECT for the table being viewed.
    fn new_query_here(&mut self) {
        let text = match self.tabs.get(self.active).map(|tab| &tab.view) {
            Some(TabView::Table(table)) => format!(
                "SELECT * FROM {} LIMIT 100;",
                quote_identifier(table.name())
            ),
            _ => String::new(),
        };
        self.new_query(text);
    }

    fn add_tab(&mut self, title: String, kind: Option<ObjectKind>, view: TabView) {
        self.tabs.push(WorkspaceTab {
            id: self.next_id,
            title,
            kind,
            view,
        });
        self.next_id += 1;
        self.activate(self.tabs.len() - 1);
    }

    /// Shows a tab. The tab bar scrolls to it by itself.
    fn activate(&mut self, ix: usize) {
        self.active = ix;
        self.focus_active();
    }

    fn focus_active(&mut self) {
        match self.tabs.get_mut(self.active).map(|tab| &mut tab.view) {
            Some(TabView::Table(table)) => table.focus_table(),
            Some(TabView::Query(query)) => query.focus_editor(),
            _ => {}
        }
    }

    fn step_tab(&mut self, step: isize) {
        let count = self.tabs.len() as isize;
        if count > 0 {
            let ix = (self.active as isize + step).rem_euclid(count);
            self.activate(ix as usize);
        }
    }

    fn close_tab(&mut self, id: u64) {
        let Some(tab) = self.tabs.iter().find(|tab| tab.id == id) else {
            return;
        };
        if matches!(&tab.view, TabView::Query(query) if query.is_busy()) {
            let title = tr!("workspace.close_title", name = tab.title);
            self.confirm_busy(title, Action::CloseTab(id));
        } else {
            self.remove_tab(id);
        }
    }

    fn confirm_busy(&mut self, title: String, action: Action) {
        let confirm = Confirm {
            title,
            description: tr!("workspace.close_busy"),
            sql: None,
            confirm: tr!("common.close"),
            action,
        };
        let request = Request::Dialog(Box::new(Dialog::Confirm(confirm)));
        self.shared.requests.push(request);
    }

    fn remove_tab(&mut self, id: u64) {
        let Some(ix) = self.tabs.iter().position(|tab| tab.id == id) else {
            return;
        };
        if let TabView::Query(query) = &self.tabs[ix].view {
            self.shared
                .settings
                .update(|settings| settings.remember_query(query.text()));
        }
        self.tabs.remove(ix);
        if self.active > ix || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        self.focus_active();
    }

    /// Whether something would be lost by closing the database now.
    fn is_busy(&self) -> bool {
        let is_busy =
            |tab: &WorkspaceTab| matches!(&tab.view, TabView::Query(query) if query.is_busy());
        self.importing.is_some() || self.tabs.iter().any(is_busy)
    }

    /// Query text goes into the history before its tab disappears.
    fn remember_drafts(&mut self) {
        let drafts: Vec<_> = self
            .tabs
            .iter()
            .filter_map(|tab| match &tab.view {
                TabView::Query(query) => Some(query.text()),
                _ => None,
            })
            .collect();
        if !drafts.is_empty() {
            self.shared.settings.update(|settings| {
                for draft in drafts {
                    settings.remember_query(draft);
                }
            });
        }
    }

    // --- Events ---

    /// Takes over what the background threads have finished.
    fn poll(&mut self, ui: &mut Ui<'_>) {
        if !std::mem::replace(&mut self.started, true) && self.shared.settings.check_updates {
            self.updating = Some(self.shared.run(updates::newer));
        }
        // Without a connection, this can wait until the next time.
        if let Some(Ok(Some(version))) = Job::poll(&mut self.updating) {
            let message = tr!("update.available", version = version);
            self.shared.success(message);
        }
        match Job::poll(&mut self.opening) {
            Some(Ok((database, schema))) => self.opened(database, schema),
            Some(Err(error)) => {
                if let Some(path) = self.forget.take() {
                    self.shared
                        .settings
                        .update(|settings| settings.forget_database(&path));
                }
                self.shared.error(&error);
            }
            None => {}
        }
        if let Some((folder, databases)) = Job::poll(&mut self.searching) {
            self.found_local_d1(&folder, databases);
        }
        match Job::poll(&mut self.schema_job) {
            Some(Ok(schema)) => {
                if self.schema != schema {
                    self.set_schema(schema);
                }
                self.open_new_table();
            }
            Some(Err(error)) => self.shared.error(&error),
            None => {}
        }
        match Job::poll(&mut self.importing) {
            Some(Ok(imported)) => self.imported(imported),
            Some(Err(error)) => self.shared.error(&error),
            None => {}
        }
        match Job::poll(&mut self.altering) {
            Some((change, Ok(()))) => self.altered(change),
            Some((_, Err(error))) => self.shared.error(&error),
            None => {}
        }
        for tab in &mut self.tabs {
            match &mut tab.view {
                TabView::Table(table) => table.poll(&self.shared),
                TabView::Query(query) => query.poll(&mut self.shared),
                TabView::Definition(_) => {}
            }
        }
        if let Some((tab, job)) = &mut self.applying {
            let tab = *tab;
            match Job::poll(job) {
                Some(Ok(())) => self.saved(tab),
                Some(Err(error)) => self.shared.error(&error),
                None => {}
            }
            if self.applying.as_ref().is_some_and(|(_, job)| job.is_none()) {
                self.applying = None;
            }
        }
        match Job::poll(&mut self.exporting) {
            Some(Ok(message)) => self.shared.success(message),
            Some(Err(error)) => self.shared.error(&error),
            None => {}
        }
        self.poll_auto_refresh(ui);
    }

    fn saved(&mut self, id: u64) {
        let tab = self.tabs.iter_mut().find(|tab| tab.id == id);
        if let Some(TabView::Table(table)) = tab.map(|tab| &mut tab.view) {
            table.refresh(&self.shared);
        }
        self.data_changed(id);
    }

    fn handle_commands(&mut self, ui: &mut Ui<'_>) {
        if ui.action(Command::OpenDatabase) {
            self.prompt_open(ui);
        }
        if ui.action(Command::NewDatabase) {
            self.prompt_create(ui);
        }
        if ui.action(Command::NewQuery) {
            self.new_query_here();
        }
        if ui.action(Command::CloseTab) {
            match self.tabs.get(self.active).map(|tab| tab.id) {
                Some(id) => self.close_tab(id),
                None => self.close_database(),
            }
        }
        if ui.action(Command::CloseDatabase) {
            self.close_database();
        }
        if ui.action(Command::NextTab) {
            self.step_tab(1);
        }
        if ui.action(Command::PreviousTab) {
            self.step_tab(-1);
        }
        if ui.action(Command::ShowShortcuts) {
            let request = Request::Dialog(Box::new(Dialog::Shortcuts));
            self.shared.requests.push(request);
        }
        if ui.action(Command::Refresh) {
            self.refresh();
        }
        if let Some(path) = ui.dropped_files().first().cloned() {
            if is_csv(&path) {
                self.import_csv(path);
            } else {
                self.open_path(path);
            }
        }
    }

    fn handle_file_dialogs(&mut self, ui: &Ui<'_>) {
        for key in ["open", "create", "local-d1", "import", "export"] {
            let path = match ui.file_dialog_outcome(key) {
                Some(FileDialogOutcome::Chosen(paths)) => paths.first().cloned(),
                Some(FileDialogOutcome::Unavailable) => {
                    let error = anyhow::anyhow!(tr!("error.file_dialog"));
                    self.shared.error(&error);
                    None
                }
                _ => None,
            };
            let Some(path) = path else {
                continue;
            };
            match key {
                "open" | "local-d1" => self.open_path(path),
                "import" => self.import_csv(path),
                "create" => self.open_with(move || Database::create(path), None),
                _ => self.export_to(path),
            }
        }
    }

    fn export_to(&mut self, path: PathBuf) {
        let Some(export) = self.export.take() else {
            return;
        };
        let Export {
            source,
            format,
            run,
        } = *export;
        // The message is made here, in the language of the interface.
        let done = path.display().to_string();
        self.exporting = Some(self.shared.run(move || {
            let count = run(&|session| export::export(session, &source, format, &path))?;
            Ok(tr_count!("export.done", count, path = done))
        }));
    }

    fn handle_requests(&mut self, ui: &mut Ui<'_>) {
        for request in std::mem::take(&mut self.shared.requests) {
            match request {
                Request::Dialog(dialog) => {
                    // A new key, so a dialog never starts with leftovers.
                    self.next_id += 1;
                    ui.open_dialog(self.next_id);
                    self.dialog = Some((self.next_id, dialog));
                }
                Request::DataChanged(tab) => self.data_changed(tab),
                Request::OpenRows { table, filter } => self.open_rows(&table, filter),
                Request::Export(export) => {
                    let extension = export.format.extension();
                    let name = super::file_name(&export.source.table);
                    let dialog = FileDialog::save_file()
                        .directory(start_directory(self.database.as_ref()))
                        .file_name(format!("{name}.{extension}"))
                        .filter(export.format.label(), &[extension]);
                    ui.show_file_dialog("export", dialog);
                    self.export = Some(export);
                }
            }
        }
    }

    fn show_dialog(&mut self, ui: &mut Ui<'_>) {
        let Some((key, dialog)) = &mut self.dialog else {
            return;
        };
        let Some(outcome) = dialog.show(ui, *key, &mut self.shared) else {
            return;
        };
        ui.close_dialog(*key);
        self.dialog = None;
        match outcome {
            Outcome::Done => {}
            Outcome::Saved(tab) => self.saved(tab),
            Outcome::Altered(change) => self.altered(change),
            Outcome::Imported(imported) => self.imported(imported),
            Outcome::Importing(job) => self.importing = Some(job),
            Outcome::Confirmed(Action::Alter { database, change }) => {
                let job = self.shared.run(move || {
                    let result = database
                        .connect()
                        .and_then(|session| change.apply(&session));
                    (change, result)
                });
                self.altering = Some(job);
            }
            Outcome::OpenLocal(database) => self.open_file(database.path, database.name),
            Outcome::Connect(remote) => self.open_with(move || Ok(Database::d1(remote)), None),
            Outcome::Confirmed(Action::Apply {
                tab,
                database,
                edit,
            }) => {
                let job = self
                    .shared
                    .run(move || edit.apply(&mut database.connect()?));
                self.applying = Some((tab, Some(job)));
            }
            Outcome::Confirmed(Action::Run { tab, statements }) => {
                let tab = self.tabs.iter_mut().find(|other| other.id == tab);
                if let Some(TabView::Query(query)) = tab.map(|tab| &mut tab.view) {
                    query.run(statements, &self.shared);
                }
            }
            Outcome::Confirmed(Action::CloseTab(id)) => self.remove_tab(id),
            Outcome::Confirmed(Action::CloseDatabase) => self.remove_database(),
            Outcome::Confirmed(Action::Quit) => ui.quit(),
        }
    }

    // --- Rendering ---

    fn show_top_bar(&mut self, ui: &mut Ui<'_>) {
        let bar = ui.row().w_fill().px(8).py(4).gap(4).items_center();
        bar.children(|ui| {
            let name = match &self.database {
                Some(database) => database.name(),
                None => "Litable".into(),
            };
            let button = ui.button(name).ghost().small().icon(IconName::Database);
            let button = button.icon_end(IconName::ChevronDown).response();
            self.show_database_menu(ui, &button);
            ui.spacer();
            if let Some(database) = &self.database {
                let locked = database.read_only();
                let remote = database.remote().is_some();
                let query = ui.button(tr!("workspace.query")).ghost().small();
                let query = query.icon(IconName::Plus);
                if query.tooltip(tr!("workspace.new_query")).clicked() {
                    self.new_query_here();
                }
                self.show_refresh_menu(ui, remote);
                let (label, hint, icon) = if locked {
                    (
                        tr!("workspace.read_only"),
                        tr!("workspace.allow_changes"),
                        IconName::Lock,
                    )
                } else {
                    (
                        tr!("workspace.writable"),
                        tr!("workspace.block_changes"),
                        IconName::Unlock,
                    )
                };
                let lock = ui.button(label).small().icon(icon).tooltip(hint);
                if lock.when(!locked, cpui::Element::ghost).clicked() {
                    self.toggle_read_only();
                }
            }
            let language = icon_button(ui, IconName::Globe, tr!("language.choose")).response();
            let mut chosen = None;
            ui.dropdown_menu(&language).children(|ui| {
                for language in Language::ALL {
                    if menu_choice(ui, language.name(), language == i18n::current()) {
                        chosen = Some(language);
                    }
                }
            });
            if let Some(language) = chosen {
                self.set_language(language);
                ui.set_locale(locale(language));
            }
            self.show_theme_menu(ui);
            self.show_help_menu(ui);
        });
    }

    fn show_help_menu(&mut self, ui: &mut Ui<'_>) {
        let button = icon_button(ui, IconName::Help, tr!("help.title")).response();
        ui.dropdown_menu(&button).children(|ui| {
            ui.menu_item(tr!("help.shortcuts"))
                .action(Command::ShowShortcuts);
            if ui.menu_item(tr!("help.about")).clicked() {
                let dialog = Dialog::About(AboutDialog::default());
                self.shared.requests.push(Request::Dialog(Box::new(dialog)));
            }
        });
    }

    fn show_theme_menu(&mut self, ui: &mut Ui<'_>) {
        let current = self.shared.settings.dark;
        let button = icon_button(ui, theme_icon(current), tr!("theme.choose")).response();
        let mut chosen = None;
        ui.dropdown_menu(&button).children(|ui| {
            for (dark, label) in [
                (None, tr!("theme.system")),
                (Some(true), tr!("theme.dark")),
                (Some(false), tr!("theme.light")),
            ] {
                let item = ui.menu_item(label).icon(theme_icon(dark));
                // Only the current choice, because `checked` keeps the menu open.
                let item = item.when(dark == current, |item| item.checked(true));
                if item.clicked() {
                    chosen = Some(dark);
                }
            }
        });
        if let Some(dark) = chosen {
            ui.set_appearance(appearance(dark));
            self.shared.settings.update(|settings| settings.dark = dark);
        }
    }

    fn show_database_menu(&mut self, ui: &mut Ui<'_>, button: &cpui::Response) {
        let mut path = None;
        let mut address = None;
        let mut clear = false;
        ui.dropdown_menu(button).children(|ui| {
            if ui
                .menu_item(tr!("workspace.open"))
                .action(Command::OpenDatabase)
                .clicked()
            {
                self.prompt_open(ui);
            }
            if ui
                .menu_item(tr!("workspace.create"))
                .action(Command::NewDatabase)
                .clicked()
            {
                self.prompt_create(ui);
            }
            if ui.menu_item(tr!("d1.connect")).clicked() {
                self.prompt_d1();
            }
            if ui.menu_item(tr!("local_d1.open")).clicked() {
                self.prompt_local_d1(ui);
            }
            if self.database.is_some() {
                ui.menu_item(tr!("workspace.close_database"))
                    .action(Command::CloseDatabase);
            }
            let current = self.database.as_ref();
            let current_path = current.and_then(|database| database.path());
            let current_d1 = current.and_then(|database| database.remote());
            let settings = &self.shared.settings;
            let recent = settings
                .recent
                .iter()
                .filter(|path| Some(path.as_path()) != current_path);
            let recent_d1 = settings
                .d1
                .iter()
                .filter(|address| Some(*address) != current_d1.map(|remote| &remote.address));
            let mut first = true;
            let mut heading = |ui: &mut Ui<'_>| {
                if std::mem::take(&mut first) {
                    ui.menu_separator();
                    ui.menu_label(tr!("workspace.recent"));
                }
            };
            for recent in recent {
                heading(ui);
                let name = recent_name(settings, recent);
                let label = format!("{name}  {}", folder(recent));
                if ui.menu_item(label).clicked() {
                    path = Some(recent.clone());
                }
            }
            for recent in recent_d1 {
                heading(ui);
                let label = format!("{}  Cloudflare D1", recent.name);
                if ui.menu_item(label).clicked() {
                    address = Some(recent.clone());
                }
            }
            if !first {
                ui.menu_separator();
                clear = ui.menu_item(tr!("workspace.clear_recent")).clicked();
            }
        });
        if let Some(path) = path {
            self.open_path(path);
        }
        if let Some(address) = address {
            self.open_d1(address);
        }
        if clear {
            self.clear_recent();
        }
    }

    fn clear_recent(&mut self) {
        self.shared.settings.update(Settings::clear_recent);
    }

    fn show_refresh_menu(&mut self, ui: &mut Ui<'_>, remote: bool) {
        let current = self.refresh.as_ref().map(|refresh| refresh.seconds);
        let hint = tr!("refresh.automatically");
        let button = match current {
            Some(seconds) => ui
                .button(tr!("unit.seconds", value = seconds))
                .small()
                .icon(IconName::Timer)
                .tooltip(hint),
            None => icon_button(ui, IconName::Timer, hint),
        };
        let button = button.response();
        let mut chosen = None;
        ui.dropdown_menu(&button).children(|ui| {
            ui.menu_label(tr!("refresh.automatically"));
            for seconds in std::iter::once(None).chain(REFRESH_INTERVALS.map(Some)) {
                let label = match seconds {
                    Some(seconds) => tr!("refresh.every", count = seconds),
                    None => tr!("refresh.off"),
                };
                if menu_choice(ui, label, seconds == current) {
                    chosen = Some(seconds);
                }
            }
            if remote {
                ui.menu_separator();
                ui.menu_label(tr!("refresh.billed"));
            }
        });
        if let Some(seconds) = chosen {
            self.set_auto_refresh(seconds);
        }
    }

    fn show_welcome(&mut self, ui: &mut Ui<'_>) {
        let opening = self.opening.is_some();
        ui.column().fill().center().children(|ui| {
            ui.column().w(440).gap(16).children(|ui| {
                ui.heading(tr!("workspace.welcome"));
                ui.text(tr!("workspace.welcome_hint"))
                    .w_fill()
                    .text_sm()
                    .muted();
                ui.row().gap(8).children(|ui| {
                    let open = ui.button(tr!("workspace.open")).primary();
                    let open = open.icon(IconName::FolderOpen).loading(opening);
                    if open.clicked() {
                        self.prompt_open(ui);
                    }
                    let create = ui.button(tr!("workspace.create")).outline();
                    let create = create.icon(IconName::FilePlus).disabled(opening);
                    if create.clicked() {
                        self.prompt_create(ui);
                    }
                });
                ui.row().gap(8).children(|ui| {
                    let connect = ui.button(tr!("d1.connect")).outline();
                    let connect = connect.icon(IconName::Cloud).disabled(opening);
                    if connect.clicked() {
                        self.prompt_d1();
                    }
                    let local = ui.button(tr!("local_d1.open")).outline();
                    let local = local.icon(IconName::Folder).disabled(opening);
                    if local.tooltip(tr!("local_d1.folder")).clicked() {
                        self.prompt_local_d1(ui);
                    }
                });
                self.show_recent(ui);
            });
        });
    }

    fn show_recent(&mut self, ui: &mut Ui<'_>) {
        let settings = &self.shared.settings;
        let Settings { recent, d1, .. } = settings;
        if recent.is_empty() && d1.is_empty() {
            return;
        }
        let mut path = None;
        let mut address = None;
        let mut clear = false;
        ui.column().w_fill().gap(2).children(|ui| {
            ui.row().w_fill().items_center().children(|ui| {
                ui.text(tr!("workspace.recent")).text_sm().muted();
                ui.spacer();
                let button = ui.button(tr!("workspace.clear_recent")).ghost().small();
                clear = button.clicked();
            });
            // Nothing is ever selected here.
            let mut selected = usize::MAX;
            for (ix, recent) in recent.iter().enumerate() {
                let (name, folder) = (recent_name(settings, recent), folder(recent));
                // The folder gets the room that the name leaves.
                let room = 50_usize.saturating_sub(name.chars().count()).max(16);
                let item = ui.sidebar_item(&mut selected, ix, name);
                let item = item.badge(shorten_start(&folder, room));
                if item.tooltip(breakable(recent)).clicked() {
                    path = Some(recent.clone());
                }
            }
            for (ix, recent) in d1.iter().enumerate() {
                let item = ui.sidebar_item(&mut selected, 1000 + ix, &recent.name);
                if item.badge("Cloudflare D1").clicked() {
                    address = Some(recent.clone());
                }
            }
        });
        if let Some(path) = path {
            self.open_path(path);
        }
        if let Some(address) = address {
            self.open_d1(address);
        }
        if clear {
            self.clear_recent();
        }
    }

    fn show_tabs(&mut self, ui: &mut Ui<'_>) {
        let titles: Vec<_> = self
            .tabs
            .iter()
            .map(|tab| (tab.id, tab.title.as_str()))
            .collect();
        let before = self.tabs[self.active].id;
        let mut selected = before;
        let mut closed = None;
        ui.row().w_fill().items_center().children(|ui| {
            // The bar takes what is left; the menu keeps its place.
            ui.column().w_fill().children(|ui| {
                ui.tabs(&mut selected, &titles)
                    .line()
                    .closable(&mut closed)
                    .aria_label(tr!("workspace.tabs"));
            });
            if titles.len() > 1 {
                let list = icon_button(ui, IconName::ChevronDown, tr!("workspace.tabs"));
                let list = list.response();
                ui.dropdown_menu(&list).children(|ui| {
                    for (id, title) in &titles {
                        if menu_choice(ui, title, *id == before) {
                            selected = *id;
                        }
                    }
                });
            }
        });
        if selected != before
            && let Some(ix) = self.tabs.iter().position(|tab| tab.id == selected)
        {
            self.activate(ix);
        }
        if let Some(id) = closed {
            self.close_tab(id);
        }
    }

    fn show_active(&mut self, ui: &mut Ui<'_>) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            let mut query = false;
            ui.column().fill().center().gap(12).children(|ui| {
                ui.text(tr!("workspace.pick_table")).text_sm().muted();
                let button = ui.button(tr!("workspace.new_query")).outline().small();
                query = button.icon(IconName::Plus).clicked();
            });
            if query {
                self.new_query_here();
            }
            return;
        };
        let Self { schema, shared, .. } = self;
        ui.key(tab.id, |ui| {
            ui.column().fill().children(|ui| match &mut tab.view {
                TabView::Table(table) => table.show(ui, shared),
                TabView::Query(query) => query.show(ui, schema, shared),
                TabView::Definition(sql) => sql_view(ui, sql),
            });
        });
    }

    fn show_database(&mut self, ui: &mut Ui<'_>) {
        ui.column().fill().children(|ui| {
            let mut width = self.sidebar_width;
            let mut event = None;
            let split = ui.resizable(&mut width).min(160).max(500).min_rest(400);
            let split = split.first(|ui| {
                ui.column().fill().bg_surface().children(|ui| {
                    let database = self.database.as_ref();
                    let writable = database.is_some_and(|database| !database.read_only());
                    event = self.sidebar.show(ui, &self.schema, writable);
                });
            });
            split.second(|ui| {
                if !self.tabs.is_empty() {
                    self.show_tabs(ui);
                }
                self.show_active(ui);
            });
            self.sidebar_width = width;
            match event {
                Some(SidebarEvent::Open(object)) => self.open_object(object, None),
                Some(SidebarEvent::NewTable) => self.prompt_new_table(),
                Some(SidebarEvent::ImportCsv) => {
                    let dialog = FileDialog::open_file()
                        .title(tr!("import.open"))
                        .directory(start_directory(self.database.as_ref()))
                        .filter("CSV", &["csv", "tsv", "txt"]);
                    ui.show_file_dialog("import", dialog);
                }
                None => {}
            }
        });
        ui.separator();
        self.show_status_bar(ui);
    }

    fn show_status_bar(&self, ui: &mut Ui<'_>) {
        let Some(database) = &self.database else {
            return;
        };
        let count = |kind| self.schema.of_kind(kind).count() as u64;
        let bar = ui.row().w_fill().px(12).py(4).gap(16).items_center();
        bar.children(|ui| {
            ui.text(database.location())
                .text_size(12)
                .muted()
                .truncate();
            ui.spacer();
            ui.text(format_args!(
                "{}, {}",
                tr_count!("workspace.tables", count(ObjectKind::Table)),
                tr_count!("workspace.views", count(ObjectKind::View)),
            ))
            .text_size(12)
            .muted();
            if let Some(size) = self.file_size {
                ui.text(format_bytes(size)).text_size(12).muted();
                ui.text(format_args!("SQLite {}", rusqlite::version()))
                    .text_size(12)
                    .muted();
            }
        });
    }
}

/// `None` follows the system.
pub fn appearance(dark: Option<bool>) -> Appearance {
    match dark {
        Some(true) => Appearance::Dark,
        Some(false) => Appearance::Light,
        None => Appearance::System,
    }
}

/// One of several choices in a menu. CPUI keeps a menu open after a click on an
/// item with `checked`, so the current choice has the check as its icon.
fn menu_choice(ui: &mut Ui<'_>, label: impl Display, current: bool) -> bool {
    let item = ui.menu_item(label);
    item.when(current, |item| item.icon(IconName::Check))
        .clicked()
}

/// A path that can go over several lines, after each folder and within long names.
pub fn breakable(path: &Path) -> String {
    const LONGEST: usize = 32;
    const BREAK: char = '\u{200b}';
    let mut text = String::new();
    let mut length = 0;
    for ch in path.to_string_lossy().chars() {
        text.push(ch);
        length += 1;
        if matches!(ch, '/' | '\\') || length == LONGEST {
            text.push(BREAK);
            length = 0;
        }
    }
    text
}

/// Leaves out the start of a long text: the end of a path says the most.
pub fn shorten_start(text: &str, limit: usize) -> String {
    let count = text.chars().count();
    if count <= limit {
        return text.to_owned();
    }
    let end: String = text.chars().skip(count + 1 - limit).collect();
    format!("…{end}")
}

/// Shows which theme is chosen, not what it looks like at the moment.
fn theme_icon(dark: Option<bool>) -> IconName {
    match dark {
        Some(true) => IconName::Moon,
        Some(false) => IconName::Sun,
        None => IconName::Monitor,
    }
}

/// For the texts that come with CPUI, which it has in a few languages only.
pub fn locale(language: Language) -> cpui::Locale {
    cpui::Locale::for_language(language.code()).unwrap_or_else(cpui::Locale::en)
}

impl cpui::App for Workspace {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        self.shared.waker = ui.waker();
        self.poll(ui);
        self.shared.has_dialog = self.dialog.is_some();
        self.handle_commands(ui);
        self.handle_file_dialogs(ui);
        ui.column().fill().children(|ui| {
            self.show_top_bar(ui);
            ui.separator();
            match self.database {
                Some(_) => self.show_database(ui),
                None => self.show_welcome(ui),
            }
        });
        if ui.files_hovering() {
            let accent = ui.theme().accent;
            ui.overlay(cpui::Place::Fill)
                .ring(2, accent)
                .children(|_| {});
        }
        if std::mem::take(&mut self.title_changed) {
            match &self.database {
                Some(database) => ui.set_title(format_args!("{} — Litable", database.name())),
                None => ui.set_title("Litable"),
            }
        }
        self.show_dialog(ui);
        self.handle_requests(ui);
        self.shared.show_notices(ui);
    }

    fn close_requested(&mut self, _: Window) -> bool {
        self.remember_drafts();
        if !self.is_busy() {
            return true;
        }
        let title = tr!("workspace.close_title", name = "Litable");
        self.confirm_busy(title, Action::Quit);
        self.shared.waker.wake();
        false
    }
}

#[cfg(test)]
impl Workspace {
    pub fn database(&self) -> Option<&Database> {
        self.database.as_ref()
    }

    pub fn settings(&self) -> &Settings {
        &self.shared.settings
    }

    pub fn selected_object(&self) -> Option<&str> {
        self.sidebar.selected()
    }

    pub fn auto_refresh(&self) -> Option<u64> {
        self.refresh.as_ref().map(|refresh| refresh.seconds)
    }

    pub fn active_title(&self) -> &str {
        &self.tabs[self.active].title
    }

    /// Ends the pause between two automatic refreshes.
    pub fn end_pause(&mut self) {
        if let Some(AutoRefresh { step, .. }) = &mut self.refresh {
            assert!(matches!(step, Step::Wait(_)));
            *step = Step::Wait(Instant::now());
        }
    }

    pub fn has_dialog(&self) -> bool {
        self.dialog.is_some()
    }

    /// Whether anything still runs in the background.
    pub fn is_working(&self) -> bool {
        let step = self.refresh.as_ref().map(|refresh| &refresh.step);
        self.opening.is_some()
            || self.searching.is_some()
            || self.schema_job.is_some()
            || self.applying.is_some()
            || self.altering.is_some()
            || self.importing.is_some()
            || self.exporting.is_some()
            || step.is_some_and(|step| match step {
                Step::Wait(until) => *until <= Instant::now(),
                _ => true,
            })
            || self.tabs.iter().any(|tab| match &tab.view {
                TabView::Table(table) => table.is_busy(),
                TabView::Query(query) => query.is_running(),
                TabView::Definition(_) => false,
            })
    }

    /// Answers the save dialog.
    pub fn save_export(&mut self, path: PathBuf) {
        assert!(self.export.is_some());
        self.export_to(path);
    }

    pub fn tab_titles(&self) -> Vec<&str> {
        self.tabs.iter().map(|tab| tab.title.as_str()).collect()
    }

    pub fn active_table(&mut self) -> Option<&mut TableTab> {
        match &mut self.tabs.get_mut(self.active)?.view {
            TabView::Table(table) => Some(table),
            _ => None,
        }
    }

    pub fn active_query(&mut self) -> Option<&mut QueryTab> {
        match &mut self.tabs.get_mut(self.active)?.view {
            TabView::Query(query) => Some(query),
            _ => None,
        }
    }

    pub fn export_active(&mut self, format: export::Format) {
        let Self {
            tabs,
            active,
            shared,
            ..
        } = self;
        match &tabs[*active].view {
            TabView::Table(table) => table.export(format, shared),
            TabView::Query(query) => query.export(format, shared),
            TabView::Definition(_) => unreachable!(),
        }
    }
}
