//! A tab with a SQL editor and its results.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::Result;
use cpui::{IconName, Key, Place, Rect, Response, Ui};

use super::{
    Command, Export, Job, Request, SECONDARY_ENTER, Shared, Submit,
    completion::{Suggestion, is_word, suggest},
    dialog::{Action, Confirm, Dialog},
    favorite_dialog::FavoriteDialog,
    grid::{Grid, GridEvent, Menu},
    row_panel::row_panel,
    table_tab::{export_menu, icon_button},
    take_submit,
};
use crate::db::{
    CancelToken, Database, Session,
    d1::Uncertain,
    export::{Format, Source},
    query::{self, Outcome, RESULT_LIMIT},
    schema::Schema,
    sql,
    value::{format_count, format_decimal},
};
use crate::i18n::{tr, tr_count};

/// A long script can have hundreds of SELECTs; only the last ones are kept.
const MAX_RESULTS: usize = 20;
const HISTORY_IN_MENU: usize = 20;
/// Suggestions shown at once.
const VISIBLE_SUGGESTIONS: usize = 8;

struct ResultSet {
    sql: String,
    rows: usize,
    truncated: bool,
    read_only: bool,
    grid: Grid,
}

/// A summary of one run of the editor.
#[derive(Default)]
struct Summary {
    statements: usize,
    changes: u64,
    /// The rows D1 had to scan, which is what Cloudflare bills.
    rows_read: Option<u64>,
    elapsed: Duration,
}

struct Execution {
    results: Vec<Outcome>,
    summary: Summary,
    error: Option<String>,
    wrote: bool,
    in_transaction: bool,
}

/// The suggestions below the caret.
struct Completion {
    /// Where the word they replace starts.
    start: usize,
    items: Vec<Suggestion>,
    selected: usize,
}

pub struct QueryTab {
    id: u64,
    database: Database,
    text: String,
    /// The editor as it was in the last frame.
    editor: Option<Response>,
    /// What to select in the next frame.
    select: Option<std::ops::Range<usize>>,
    /// The selection in the last frame, for when the tab is shown again.
    selection: std::ops::Range<usize>,
    take_focus: bool,
    completion: Option<Completion>,
    /// One session for the life of the tab, so TEMP tables and transactions last.
    session: Arc<Mutex<Option<Session>>>,
    results: Vec<ResultSet>,
    selected: usize,
    summary: Option<Summary>,
    error: Option<String>,
    in_transaction: bool,
    show_row: bool,
    panel_width: f32,
    editor_height: f32,
    cancel: CancelToken,
    running: Option<Job<Execution>>,
}

impl Drop for QueryTab {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl QueryTab {
    pub fn new(id: u64, database: Database, text: String) -> Self {
        Self {
            id,
            database,
            // The sample query is replaced as soon as the user types.
            select: Some(0..text.len()),
            text,
            editor: None,
            selection: 0..0,
            take_focus: true,
            completion: None,
            session: Default::default(),
            results: vec![],
            selected: 0,
            summary: None,
            error: None,
            in_transaction: false,
            show_row: false,
            panel_width: 300.,
            editor_height: 240.,
            cancel: CancelToken::default(),
            running: None,
        }
    }

    pub fn focus_editor(&mut self) {
        if self.select.is_none() {
            self.select = Some(self.selection.clone());
        }
        self.take_focus = true;
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Closing or replacing the connection would discard the user's work.
    pub fn is_busy(&self) -> bool {
        self.in_transaction || self.running.is_some()
    }

    pub fn set_database(&mut self, database: Database) {
        self.database = database;
        self.session = Default::default();
    }

    fn run_statement(&mut self, ui: &Ui<'_>, shared: &mut Shared) {
        let selection = self
            .editor
            .and_then(|editor| ui.text_selection(&editor))
            .map(|selection| (selection.range(), selection.caret));
        let (range, caret) = selection.unwrap_or((0..0, self.text.len()));
        let selected = self.text.get(range).unwrap_or_default();
        let statements = if selected.trim().is_empty() {
            sql::statement_at(&self.text, caret)
                .map(|range| vec![self.text[range].to_string()])
                .unwrap_or_default()
        } else {
            split(selected)
        };
        self.confirm_and_run(statements, shared);
    }

    fn confirm_and_run(&mut self, statements: Vec<String>, shared: &mut Shared) {
        if self.running.is_some() || statements.is_empty() {
            return;
        }
        shared
            .settings
            .update(|settings| settings.remember_query(&statements.join(";\n")));
        let risky = statements
            .iter()
            .find_map(|statement| Some((statement.clone(), sql::risk(statement)?)));
        let Some((statement, risk)) = risky.filter(|_| !self.database.read_only()) else {
            self.run(statements, shared);
            return;
        };
        let confirm = Confirm {
            title: tr!("query.confirm_title"),
            description: risk.description(),
            sql: Some(statement),
            confirm: tr!("query.run"),
            action: Action::Run {
                tab: self.id,
                statements,
            },
        };
        shared
            .requests
            .push(Request::Dialog(Box::new(Dialog::Confirm(confirm))));
    }

    pub fn run(&mut self, statements: Vec<String>, shared: &Shared) {
        if self.running.is_some() {
            return;
        }
        self.cancel = CancelToken::default();
        let database = self.database.clone();
        let session = self.session.clone();
        let cancel = self.cancel.clone();
        self.running = Some(shared.run(move || execute(&database, &session, &cancel, &statements)));
    }

    /// Takes over what the background thread has finished.
    pub fn poll(&mut self, shared: &mut Shared) {
        let Some(execution) = Job::poll(&mut self.running) else {
            return;
        };
        self.in_transaction = execution.in_transaction;
        self.summary = Some(execution.summary);
        self.error = execution.error;
        self.results = execution
            .results
            .into_iter()
            .map(|outcome| {
                let mut grid = Grid::default();
                let rows = outcome.rows.len();
                grid.set_data(outcome.columns, outcome.rows);
                ResultSet {
                    sql: outcome.sql,
                    rows,
                    truncated: outcome.truncated,
                    read_only: outcome.read_only,
                    grid,
                }
            })
            .collect();
        self.selected = self.results.len().saturating_sub(1);
        if execution.wrote {
            shared.requests.push(Request::DataChanged(self.id));
        }
    }

    pub fn export(&self, format: Format, shared: &mut Shared) {
        let Some(result) = self.results.get(self.selected) else {
            return;
        };
        let source = Source {
            sql: result.sql.clone(),
            parameters: vec![],
            table: "query_result".into(),
            quoted: None,
        };
        let session = self.session.clone();
        // The query runs again on this tab's session, so rows beyond the
        // display limit and TEMP tables are exported too.
        shared.requests.push(Request::Export(Box::new(Export {
            source,
            format,
            run: Box::new(move |export| match &*session.lock().unwrap() {
                Some(session) => export(session),
                None => anyhow::bail!(tr!("error.run_before_export")),
            }),
        })));
    }

    fn show_favorites(&self, ui: &mut Ui<'_>, shared: &mut Shared, chosen: &mut Option<String>) {
        let favorites = icon_button(ui, IconName::Star, tr!("favorite.title")).response();
        let mut removed = None;
        ui.dropdown_menu(&favorites).children(|ui| {
            let sql = self.selected_text(ui).trim();
            let save = ui.menu_item(tr!("favorite.save_as")).icon(IconName::Plus);
            if save.disabled(sql.is_empty()).clicked() {
                let dialog = Dialog::Favorite(FavoriteDialog::new(sql.to_owned()));
                shared.requests.push(Request::Dialog(Box::new(dialog)));
            }
            let favorites = &shared.settings.favorites;
            if favorites.is_empty() {
                return;
            }
            ui.menu_separator();
            for (name, sql) in favorites {
                if ui.menu_item(name).description(one_line(sql)).clicked() {
                    *chosen = Some(sql.clone());
                }
            }
            ui.menu_separator();
            ui.submenu(tr!("favorite.remove")).children(|ui| {
                for name in favorites.keys() {
                    if ui.menu_item(name).icon(IconName::Trash).clicked() {
                        removed = Some(name.clone());
                    }
                }
            });
        });
        if let Some(name) = removed {
            shared
                .settings
                .update(|settings| _ = settings.favorites.remove(&name));
        }
    }

    /// The selected part of the editor, or everything.
    fn selected_text(&self, ui: &Ui<'_>) -> &str {
        self.editor
            .and_then(|editor| ui.text_selection(&editor))
            .and_then(|selection| self.text.get(selection.range()))
            .filter(|selected| !selected.trim().is_empty())
            .unwrap_or(&self.text)
    }

    fn add_query(&mut self, sql: &str) {
        // Added at the end, so whatever is already there is not lost.
        let current = self.text.trim_end();
        let text = match current {
            "" => sql.to_string(),
            _ if current.ends_with(';') => format!("{current}\n\n{sql}"),
            _ => format!("{current};\n\n{sql}"),
        };
        let start = text.len() - sql.len();
        self.text = text;
        self.select = Some(start..start);
        self.take_focus = true;
    }

    pub fn show(&mut self, ui: &mut Ui<'_>, schema: &Schema, shared: &mut Shared) {
        if !shared.has_dialog {
            match take_submit(ui) {
                Some(Submit::One) => self.run_statement(ui, shared),
                Some(Submit::All) => self.confirm_and_run(split(&self.text), shared),
                None => {}
            }
        }
        if ui.action(Command::ToggleRowPanel) {
            self.show_row = !self.show_row;
        }
        self.show_toolbar(ui, shared);
        ui.separator();
        let mut height = self.editor_height;
        ui.resizable(&mut height)
            .vertical()
            .min(80)
            .min_rest(120)
            .first(|ui| self.show_editor(ui, schema))
            .second(|ui| self.show_results(ui));
        self.editor_height = height;
    }

    fn show_toolbar(&mut self, ui: &mut Ui<'_>, shared: &mut Shared) {
        let running = self.running.is_some();
        let bar = ui.row().w_fill().px(8).py(4).gap(6).items_center();
        bar.children(|ui| {
            if running {
                let stop = ui.button(tr!("query.stop")).small().outline();
                if stop.icon(IconName::Stop).clicked() {
                    self.cancel.cancel();
                }
            } else {
                let run = ui.button(tr!("query.run")).small().primary();
                let hint = format!("{}  {SECONDARY_ENTER}", tr!("query.run_hint"));
                if run.icon(IconName::Play).tooltip(hint).clicked() {
                    self.run_statement(ui, shared);
                }
            }
            let run_all = ui.button(tr!("query.run_all")).small().ghost();
            let run_all = run_all.tooltip(tr!("query.run_all_hint"));
            if run_all.disabled(running).clicked() {
                self.confirm_and_run(split(&self.text), shared);
            }
            if self.in_transaction {
                ui.badge(tr!("query.open_transaction")).warning();
                for command in ["Commit", "Rollback"] {
                    let button = ui.button(command).small().outline();
                    if button.disabled(running).clicked() {
                        self.run(vec![command.to_uppercase()], shared);
                    }
                }
            }
            ui.spacer();
            let history = icon_button(ui, IconName::History, tr!("query.history")).response();
            let mut chosen = None;
            ui.dropdown_menu(&history).children(|ui| {
                let queries = &shared.settings.history;
                if queries.is_empty() {
                    ui.menu_label(tr!("query.no_history"));
                }
                for sql in queries.iter().take(HISTORY_IN_MENU) {
                    if ui.menu_item(one_line(sql)).clicked() {
                        chosen = Some(sql.clone());
                    }
                }
            });
            self.show_favorites(ui, shared, &mut chosen);
            if let Some(sql) = chosen {
                self.add_query(&sql);
            }
            let result = self.results.get(self.selected);
            let exportable = !running && result.is_some_and(|result| result.read_only);
            let export = icon_button(ui, IconName::Download, tr!("query.export"));
            let export = export.disabled(!exportable).response();
            if let Some(format) = export_menu(ui, &export) {
                self.export(format, shared);
            }
            if icon_button(ui, IconName::PanelRight, tr!("common.row_panel")).clicked() {
                self.show_row = !self.show_row;
            }
        });
    }

    fn show_editor(&mut self, ui: &mut Ui<'_>, schema: &Schema) {
        let accepted = self.completion_keys(ui);
        let before = self.text.len();
        let editor = ui.column().fill().px(8).py(6).children(|ui| {
            ui.textarea(&mut self.text)
                .h_fill()
                .mono()
                .no_wrap()
                .unframed()
                .placeholder("SELECT * FROM …")
                .aria_label(tr!("query.editor"))
                .response()
        });
        self.editor = Some(editor);
        if std::mem::take(&mut self.take_focus) {
            ui.focus(&editor);
        }
        if let Some(range) = self.select.take() {
            ui.select_text(&editor, range);
        }
        let selection = ui.text_selection(&editor);
        let caret = selection.as_ref().map(|selection| selection.caret);
        if let Some(selection) = &selection {
            self.selection = selection.range();
        }
        if accepted {
            self.accept(ui, &editor, caret);
        } else if editor.changed() {
            self.completion = caret.and_then(|caret| {
                // Only while typing a name, not after pasting or deleting.
                let typed = self.text.get(..caret)?.chars().next_back()?;
                let more = self.text.len() > before && !editor.pasted();
                let (start, items) = suggest(schema, &self.text, caret);
                let wanted = more && (is_word(typed) || typed == '.') && !items.is_empty();
                wanted.then_some(Completion {
                    start,
                    items,
                    selected: 0,
                })
            });
        } else if !editor.focused() {
            self.completion = None;
        }
        let place = selection.map(|selection| selection.caret_rect);
        if let Some(chosen) = place.and_then(|place| self.show_completion(ui, place)) {
            if let Some(completion) = &mut self.completion {
                completion.selected = chosen;
            }
            self.accept(ui, &editor, caret);
            ui.focus(&editor);
        }
    }

    /// Keys for the list of suggestions, taken before the editor sees them.
    fn completion_keys(&mut self, ui: &mut Ui<'_>) -> bool {
        let Some(completion) = &mut self.completion else {
            return false;
        };
        let count = completion.items.len();
        if ui.take_key(Key::Down) {
            completion.selected = (completion.selected + 1) % count;
        }
        if ui.take_key(Key::Up) {
            completion.selected = (completion.selected + count - 1) % count;
        }
        if ui.take_key(Key::Escape) {
            self.completion = None;
            return false;
        }
        ui.take_key(Key::Enter) || ui.take_key(Key::Tab)
    }

    fn accept(&mut self, ui: &mut Ui<'_>, editor: &Response, caret: Option<usize>) {
        if let (Some(completion), Some(caret)) = (self.completion.take(), caret)
            && let Some((_, insert)) = completion.items.get(completion.selected)
        {
            ui.replace_text(editor, completion.start..caret, insert);
        }
    }

    /// Returns the suggestion that was clicked.
    fn show_completion(&self, ui: &mut Ui<'_>, caret: Rect) -> Option<usize> {
        let completion = self.completion.as_ref()?;
        let theme = ui.theme();
        // The selected one is always in view.
        let first = (completion.selected + 1).saturating_sub(VISIBLE_SUGGESTIONS);
        let mut chosen = None;
        ui.overlay(Place::Below(caret))
            .flex_col()
            .w(260)
            .p(4)
            .rounded_md()
            .bg_surface()
            .bordered()
            .shadow_md()
            .children(|ui| {
                let items = completion.items.iter().enumerate();
                for (ix, (label, _)) in items.skip(first).take(VISIBLE_SUGGESTIONS) {
                    let row = ui
                        .row()
                        .w_fill()
                        .px(8)
                        .py(3)
                        .rounded_sm()
                        .when(ix == completion.selected, |row| row.bg(theme.muted))
                        .hover(|style| style.bg(theme.muted));
                    let ((), row) = row.children_with_response(|ui| {
                        ui.text(label).text_sm().mono().truncate();
                    });
                    if row.pressed() {
                        chosen = Some(ix);
                    }
                }
            });
        chosen
    }

    fn show_results(&mut self, ui: &mut Ui<'_>) {
        let running = self.running.is_some();
        let Some(summary) = &self.summary else {
            ui.row().fill().center().gap(8).children(|ui| {
                if running {
                    ui.spinner().size(14);
                    ui.text(tr!("query.running")).text_sm().muted();
                } else {
                    ui.text(tr!("query.hint", keys = SECONDARY_ENTER))
                        .text_sm()
                        .muted();
                }
            });
            return;
        };
        if self.results.len() > 1 {
            let tabs: Vec<_> = self
                .results
                .iter()
                .enumerate()
                .map(|(ix, result)| {
                    let rows = format_count(result.rows as u64);
                    (ix, tr!("query.result", number = ix + 1, rows = rows))
                })
                .collect();
            ui.tabs(&mut self.selected, &tabs)
                .line()
                .aria_label(tr!("query.results"));
        }
        if let Some(error) = &self.error {
            ui.column().w_fill().p(8).children(|ui| {
                ui.alert(error).title(tr!("query.failed")).danger();
            });
        }
        let summary = summary_text(summary, self.results.get(self.selected));
        let show_row = self.show_row;
        let mut event = None;
        ui.column().fill().children(|ui| {
            let Some(result) = self.results.get_mut(self.selected) else {
                return;
            };
            let empty = tr!("query.no_rows");
            ui.key(self.selected, |ui| {
                if !show_row {
                    event = result.grid.show(ui, false, Menu::Read, &empty);
                    return;
                }
                let split = ui.resizable(&mut self.panel_width).size_second();
                let split = split.min(200).max(700).first(|ui| {
                    event = result.grid.show(ui, false, Menu::Read, &empty);
                });
                split.second(|ui| row_panel(ui, &result.grid));
            });
        });
        match event {
            // Cells that are cut off can be read in the row panel.
            Some(GridEvent::Activate) => self.show_row = true,
            Some(GridEvent::ToggleRowPanel) => self.show_row = !self.show_row,
            _ => {}
        }
        ui.separator();
        let bar = ui.row().w_fill().px(8).py(4).gap(8).items_center();
        bar.children(|ui| {
            ui.text(summary).text_sm().muted();
            if running {
                ui.spinner().size(14);
            }
        });
    }
}

/// Runs the statements one by one and stops at the first error.
fn execute(
    database: &Database,
    session: &Mutex<Option<Session>>,
    cancel: &CancelToken,
    statements: &[String],
) -> Execution {
    let mut execution = Execution {
        results: vec![],
        summary: Summary::default(),
        error: None,
        wrote: false,
        in_transaction: false,
    };
    let mut slot = session.lock().unwrap();
    let result = (|| -> Result<()> {
        let session = match &mut *slot {
            Some(session) => session,
            slot => slot.insert(database.connect()?),
        };
        cancel.attach(session)?;
        for statement in statements {
            // An interrupt only affects the query that is running at that moment.
            anyhow::ensure!(!cancel.is_cancelled(), tr!("error.cancelled"));
            let outcome = query::run(session, statement)?;
            execution.summary.statements += 1;
            execution.summary.changes += outcome.changes;
            execution.summary.rows_read = add(execution.summary.rows_read, outcome.rows_read);
            execution.summary.elapsed += outcome.elapsed;
            execution.wrote |= !outcome.read_only;
            if !outcome.columns.is_empty() {
                execution.results.push(outcome);
                if execution.results.len() > MAX_RESULTS {
                    execution.results.remove(0);
                }
            }
        }
        Ok(())
    })();
    if let Err(error) = result {
        // The change may have been made, so the tables have to be read again.
        let uncertain = error.is::<Uncertain>();
        execution.wrote |= uncertain;
        let message = if cancel.is_cancelled() && !uncertain {
            tr!("query.stopped")
        } else {
            crate::db::message(&error)
        };
        let done = execution.summary.statements;
        execution.error = Some(match (statements.len(), done) {
            (1, _) => message,
            (_, 0) => tr!("query.first_failed", message = message),
            // Finished statements are not undone, and that has to be clear.
            _ => tr!(
                "query.later_failed",
                number = done + 1,
                message = message,
                done = done
            ),
        });
    }
    execution.in_transaction = slot.as_ref().is_some_and(Session::in_transaction);
    execution
}

fn add(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    a.into_iter().chain(b).reduce(|a, b| a + b)
}

fn split(text: &str) -> Vec<String> {
    sql::statements(text)
        .into_iter()
        .map(|range| text[range].to_string())
        .collect()
}

fn one_line(sql: &str) -> String {
    const MAX_CHARS: usize = 70;
    let line = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(MAX_CHARS) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    }
}

fn summary_text(summary: &Summary, result: Option<&ResultSet>) -> String {
    let mut parts = Vec::new();
    if let Some(result) = result {
        parts.push(if result.truncated {
            tr!("query.truncated", count = format_count(RESULT_LIMIT as u64))
        } else {
            tr_count!("count.rows", result.rows as u64)
        });
    }
    if summary.changes > 0 {
        parts.push(tr_count!("count.changed", summary.changes));
    }
    if summary.statements > 1 || parts.is_empty() {
        parts.push(tr_count!("count.statements", summary.statements as u64));
    }
    if let Some(rows) = summary.rows_read {
        parts.push(tr_count!("count.read", rows));
    }
    parts.push(format_elapsed(summary.elapsed));
    parts.join(" · ")
}

fn format_elapsed(elapsed: Duration) -> String {
    if elapsed < Duration::from_millis(1) {
        tr!("unit.milliseconds", value = "< 1")
    } else if elapsed < Duration::from_secs(1) {
        tr!("unit.milliseconds", value = elapsed.as_millis())
    } else {
        tr!(
            "unit.seconds",
            value = format_decimal(elapsed.as_secs_f64(), 2)
        )
    }
}

#[cfg(test)]
impl QueryTab {
    pub fn set_text(&mut self, text: &str) {
        self.text = text.into();
        self.select = Some(text.len()..text.len());
        self.take_focus = true;
    }

    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn result(&mut self) -> Option<&mut Grid> {
        Some(&mut self.results.get_mut(self.selected)?.grid)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testing::TempDatabase;

    #[test]
    fn stops_at_the_first_error_and_keeps_the_connection() {
        let temp = TempDatabase::new("");
        let slot = Mutex::new(None);
        let run = |sql: &str| execute(&temp.database, &slot, &CancelToken::default(), &split(sql));
        let first = run("BEGIN; CREATE TABLE a(x); INSERT INTO a VALUES (1), (2); WRONG; SELECT 1");
        assert!(first.in_transaction && first.wrote);
        assert_eq!(first.summary.statements, 3);
        assert_eq!(first.summary.changes, 2);
        assert!(first.error.unwrap().starts_with("Statement 4"));

        let second = run("ROLLBACK; SELECT count(*) FROM sqlite_schema");
        assert!(!second.in_transaction && second.error.is_none());
        assert_eq!(second.results.len(), 1);
    }

    #[test]
    fn endless_queries_can_be_stopped() {
        let temp = TempDatabase::new("");
        let cancel = CancelToken::default();
        let stopper = std::thread::spawn({
            let cancel = cancel.clone();
            move || {
                std::thread::sleep(Duration::from_millis(150));
                cancel.cancel();
            }
        });
        let endless = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n)
                       SELECT count(*) FROM n";
        let execution = execute(&temp.database, &Mutex::new(None), &cancel, &split(endless));
        stopper.join().unwrap();
        assert_eq!(execution.error.as_deref(), Some("Stopped"));
    }

    #[test]
    fn formats_durations() {
        assert_eq!(format_elapsed(Duration::from_micros(10)), "< 1 ms");
        assert_eq!(format_elapsed(Duration::from_millis(25)), "25 ms");
        assert_eq!(format_elapsed(Duration::from_millis(1500)), "1.50 s");
    }
}
