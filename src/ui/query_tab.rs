//! A tab with a SQL editor and its results.

use std::{
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::Result;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Task, Window,
    component::{
        ActiveTheme as _, Disableable as _, IconName, Selectable as _, Sizable as _,
        WindowExt as _,
        alert::Alert,
        button::{Button, ButtonVariant, ButtonVariants as _},
        h_flex,
        input::{Editor, EditorState},
        menu::{DropdownMenu as _, PopupMenuItem},
        resizable::{h_resizable, resizable_panel, v_resizable},
        spinner::Spinner,
        tab::{Tab, TabBar},
        table::{DataTable, TableEvent, TableState},
        tag::Tag,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px,
};

use super::{
    CopyCell, CopyRow, QUERY_CONTEXT, RunAll, RunStatement, SECONDARY_ENTER, ToggleRowPanel,
    completion::{SharedSchema, SqlCompletion},
    edit_dialog::sql_preview,
    export_with_prompt,
    grid::{self, Grid},
    row_panel::row_panel,
    table_tab::TabEvent,
};
use crate::i18n::{tr, tr_count};
use crate::{
    db::{
        CancelToken, Database, Session,
        d1::Uncertain,
        export::{Format, Source},
        query::{self, Outcome, RESULT_LIMIT},
        sql,
        value::{format_count, format_decimal},
    },
    settings::Settings,
};

/// A long script can have hundreds of SELECTs; only the last ones are kept.
const MAX_RESULTS: usize = 20;
const HISTORY_IN_MENU: usize = 20;

struct ResultSet {
    sql: String,
    rows: usize,
    truncated: bool,
    read_only: bool,
    table: Entity<TableState<Grid>>,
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

pub struct QueryTab {
    database: Database,
    editor: Entity<EditorState>,
    /// One session for the life of the tab, so TEMP tables and transactions last.
    session: Arc<Mutex<Option<Session>>>,
    results: Vec<ResultSet>,
    selected: usize,
    summary: Option<Summary>,
    error: Option<SharedString>,
    in_transaction: bool,
    running: bool,
    show_row: bool,
    cancel: CancelToken,
    task: Task<()>,
    focus_handle: FocusHandle,
}

impl EventEmitter<TabEvent> for QueryTab {}

impl Focusable for QueryTab {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Drop for QueryTab {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl QueryTab {
    pub fn new(
        database: Database,
        text: String,
        schema: SharedSchema,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .language("sql")
                .line_number(true)
                .placeholder("SELECT * FROM …")
                .default_value(text);
            editor.lsp_mut().completion_provider = Some(Rc::new(SqlCompletion::new(schema)));
            // The sample query is replaced as soon as the user types.
            editor.select_all(window, cx);
            editor
        });
        Self {
            database,
            editor,
            session: Default::default(),
            results: vec![],
            selected: 0,
            summary: None,
            error: None,
            in_transaction: false,
            running: false,
            show_row: false,
            cancel: CancelToken::default(),
            task: Task::ready(()),
            focus_handle: cx.focus_handle(),
        }
    }

    pub fn focus_editor(&self, window: &mut Window, cx: &mut App) {
        self.editor
            .update(cx, |editor, cx| editor.focus(window, cx));
    }

    pub fn text(&self, cx: &App) -> SharedString {
        self.editor.read(cx).value()
    }

    /// Closing or replacing the connection would discard the user's work.
    pub fn is_busy(&self) -> bool {
        self.in_transaction || self.running
    }

    pub fn set_database(&mut self, database: Database, cx: &mut Context<Self>) {
        self.database = database;
        self.session = Default::default();
        cx.notify();
    }

    fn run_statement(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        let selected = editor.selected_value();
        let statements = if selected.trim().is_empty() {
            let text = editor.value();
            sql::statement_at(&text, editor.cursor())
                .map(|range| vec![text[range].to_string()])
                .unwrap_or_default()
        } else {
            split(&selected)
        };
        self.confirm_and_run(statements, window, cx);
    }

    fn run_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let statements = split(&self.text(cx));
        self.confirm_and_run(statements, window, cx);
    }

    fn confirm_and_run(
        &mut self,
        statements: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.running || statements.is_empty() {
            return;
        }
        Settings::update(cx, |settings| {
            settings.remember_query(&statements.join(";\n"));
        });
        let risky = statements
            .iter()
            .find_map(|statement| Some((statement.clone(), sql::risk(statement)?)));
        let Some((statement, risk)) = risky.filter(|_| !self.database.read_only()) else {
            self.run(statements, window, cx);
            return;
        };
        let this = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, cx| {
            let this = this.clone();
            let statements = statements.clone();
            alert
                .title(tr!("query.confirm_title"))
                .description(
                    v_flex()
                        .gap_2()
                        .child(risk.description())
                        .child(sql_preview(statement.clone(), cx)),
                )
                .confirm()
                .cancel_text(tr!("common.cancel"))
                .ok_text(tr!("query.run"))
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, window, cx| {
                    _ = this.update(cx, |this, cx| this.run(statements.clone(), window, cx));
                    true
                })
        });
    }

    fn run(&mut self, statements: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        self.running = true;
        self.cancel = CancelToken::default();
        cx.notify();

        let database = self.database.clone();
        let session = self.session.clone();
        let cancel = self.cancel.clone();
        self.task = cx.spawn_in(window, async move |this, cx| {
            let execution = cx
                .background_spawn(async move { execute(&database, &session, &cancel, &statements) })
                .await;
            _ = this.update_in(cx, |this, window, cx| this.finished(execution, window, cx));
        });
    }

    fn finished(&mut self, execution: Execution, window: &mut Window, cx: &mut Context<Self>) {
        self.running = false;
        self.in_transaction = execution.in_transaction;
        self.summary = Some(execution.summary);
        self.error = execution.error.map(Into::into);
        self.results = execution
            .results
            .into_iter()
            .map(|outcome| {
                let mut grid =
                    Grid::new(|| tr!("query.no_rows")).menu_target(self.focus_handle.clone());
                let rows = outcome.rows.len();
                let columns = outcome.columns.into_iter().map(Into::into).collect();
                grid.set_data(columns, outcome.rows);
                let table = grid::new_table(grid, window, cx);
                cx.subscribe(&table, |_, _, event, cx| {
                    if matches!(event, TableEvent::SelectCell(..) | TableEvent::SelectRow(_)) {
                        cx.notify();
                    }
                })
                .detach();
                ResultSet {
                    sql: outcome.sql,
                    rows,
                    truncated: outcome.truncated,
                    read_only: outcome.read_only,
                    table,
                }
            })
            .collect();
        self.selected = self.results.len().saturating_sub(1);
        if execution.wrote {
            cx.emit(TabEvent::DataChanged);
        }
        cx.notify();
    }

    fn stop(&mut self) {
        self.cancel.cancel();
    }

    pub fn export(&mut self, format: Format, window: &mut Window, cx: &mut Context<Self>) {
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
        export_with_prompt(
            &self.database,
            source,
            format,
            move |export| match &*session.lock().unwrap() {
                Some(session) => export(session),
                None => anyhow::bail!(tr!("error.run_before_export")),
            },
            window,
            cx,
        )
        .detach();
    }

    fn use_history(&mut self, sql: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| {
            // Added at the end, so whatever is already there is not lost.
            let current = editor.value();
            let current = current.trim_end();
            let text = match current {
                "" => sql.to_string(),
                _ if current.ends_with(';') => format!("{current}\n\n{sql}"),
                _ => format!("{current};\n\n{sql}"),
            };
            let line = text[..text.len() - sql.len()].matches('\n').count() as u32;
            editor.set_value(text, window, cx);
            editor.set_cursor_position(
                gpui_kit::component::input::Position::new(line, 0),
                window,
                cx,
            );
        });
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let exportable = !self.running
            && self
                .results
                .get(self.selected)
                .is_some_and(|result| result.read_only);
        let export = cx.entity().downgrade();
        let history = cx.entity().downgrade();
        h_flex()
            .px_2()
            .py_1()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(if self.running {
                Button::new("stop")
                    .small()
                    .outline()
                    .icon(IconName::Square)
                    .label(tr!("query.stop"))
                    .on_click(cx.listener(|this, _, _, _| this.stop()))
            } else {
                Button::new("run")
                    .small()
                    .primary()
                    .icon(IconName::Play)
                    .label(tr!("query.run"))
                    .tooltip_with_action(tr!("query.run_hint"), &RunStatement, Some(QUERY_CONTEXT))
                    .on_click(cx.listener(|this, _, window, cx| this.run_statement(window, cx)))
            })
            .child(
                Button::new("run-all")
                    .small()
                    .ghost()
                    .label(tr!("query.run_all"))
                    .tooltip_with_action(tr!("query.run_all_hint"), &RunAll, Some(QUERY_CONTEXT))
                    .disabled(self.running)
                    .on_click(cx.listener(|this, _, window, cx| this.run_all(window, cx))),
            )
            .when(self.in_transaction, |this| {
                this.child(
                    Tag::warning()
                        .outline()
                        .small()
                        .child(tr!("query.open_transaction")),
                )
                .child(
                    Button::new("commit")
                        .small()
                        .outline()
                        .label("Commit")
                        .disabled(self.running)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.run(vec!["COMMIT".into()], window, cx);
                        })),
                )
                .child(
                    Button::new("rollback")
                        .small()
                        .outline()
                        .label("Rollback")
                        .disabled(self.running)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.run(vec!["ROLLBACK".into()], window, cx);
                        })),
                )
            })
            .child(div().flex_1())
            .child(
                Button::new("history")
                    .small()
                    .ghost()
                    .icon(gpui_kit::assets::IconName::RotateCcwClock)
                    .tooltip(tr!("query.history"))
                    .dropdown_menu(move |menu, _, cx| {
                        let queries: Vec<_> = cx
                            .global::<Settings>()
                            .history
                            .iter()
                            .take(HISTORY_IN_MENU)
                            .cloned()
                            .collect();
                        if queries.is_empty() {
                            return menu.label(tr!("query.no_history"));
                        }
                        queries.into_iter().fold(menu.max_w(px(480.)), |menu, sql| {
                            let history = history.clone();
                            menu.item(PopupMenuItem::new(one_line(&sql)).on_click(
                                move |_, window, cx| {
                                    _ = history
                                        .update(cx, |this, cx| this.use_history(&sql, window, cx));
                                },
                            ))
                        })
                    }),
            )
            .child(
                Button::new("export-result")
                    .small()
                    .ghost()
                    .icon(gpui_kit::assets::IconName::Download)
                    .tooltip(tr!("query.export"))
                    .disabled(!exportable)
                    .dropdown_menu(move |menu, _, _| {
                        Format::ALL.into_iter().fold(menu, |menu, format| {
                            let export = export.clone();
                            menu.item(
                                PopupMenuItem::new(tr!(
                                    "common.export_to",
                                    format = format.label()
                                ))
                                .on_click(move |_, window, cx| {
                                    _ = export
                                        .update(cx, |this, cx| this.export(format, window, cx));
                                }),
                            )
                        })
                    }),
            )
            .child(
                Button::new("row-panel-toggle")
                    .small()
                    .ghost()
                    .icon(IconName::PanelRight)
                    .tooltip(tr!("common.row_panel"))
                    .selected(self.show_row)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_row = !this.show_row;
                        cx.notify();
                    })),
            )
    }

    fn render_results(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let Some(summary) = &self.summary else {
            return h_flex()
                .size_full()
                .justify_center()
                .gap_2()
                .text_sm()
                .text_color(muted)
                .map(|this| {
                    if self.running {
                        this.child(Spinner::new().small())
                            .child(tr!("query.running"))
                    } else {
                        this.child(tr!("query.hint", keys = SECONDARY_ENTER))
                    }
                })
                .into_any_element();
        };
        let result = self.results.get(self.selected);
        v_flex()
            .size_full()
            .when(self.results.len() > 1, |this| {
                this.child(
                    TabBar::new("results")
                        .underline()
                        .small()
                        .px_2()
                        .children(self.results.iter().enumerate().map(|(ix, result)| {
                            Tab::new().label(tr!(
                                "query.result",
                                number = ix + 1,
                                rows = format_count(result.rows as u64)
                            ))
                        }))
                        .selected_index(self.selected)
                        .on_click(cx.listener(|this, ix: &usize, _, cx| {
                            this.selected = *ix;
                            cx.notify();
                        })),
                )
            })
            .when_some(self.error.clone(), |this, error| {
                this.child(
                    div()
                        .p_2()
                        .child(Alert::error("query-error", error).title(tr!("query.failed"))),
                )
            })
            .child(div().flex_1().min_h_0().when_some(result, |this, result| {
                let table = DataTable::new(&result.table)
                    .small()
                    .stripe(true)
                    .bordered(false)
                    .accessibility_label(tr!("query.results"));
                let state = result.table.read(cx);
                this.child(
                    h_resizable("result-and-row")
                        .child(resizable_panel().child(table))
                        .child(
                            resizable_panel()
                                .size(px(300.))
                                .size_range(px(200.)..px(700.))
                                .visible(self.show_row)
                                .child(row_panel(state.delegate(), grid::selected_row(state), cx)),
                        ),
                )
            }))
            .child(
                h_flex()
                    .px_2()
                    .py_1()
                    .gap_2()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .text_sm()
                    .text_color(muted)
                    .child(
                        div()
                            .id("query-summary")
                            .child(summary_text(summary, result)),
                    )
                    .when(self.running, |this| this.child(Spinner::new().small())),
            )
            .into_any_element()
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

impl Render for QueryTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .key_context(QUERY_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(
                cx.listener(|this, _: &RunStatement, window, cx| this.run_statement(window, cx)),
            )
            .on_action(cx.listener(|this, _: &RunAll, window, cx| this.run_all(window, cx)))
            .on_action(cx.listener(|this, _: &CopyCell, _, cx| {
                if let Some(result) = this.results.get(this.selected) {
                    grid::copy_cell(&result.table, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CopyRow, _, cx| {
                if let Some(result) = this.results.get(this.selected) {
                    grid::copy_row(&result.table, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleRowPanel, _, cx| {
                this.show_row = !this.show_row;
                cx.notify();
            }))
            .child(self.render_toolbar(cx))
            .child(
                div().flex_1().min_h_0().child(
                    v_resizable("editor-and-results")
                        .child(
                            resizable_panel()
                                .size(px(240.))
                                .size_range(px(80.)..px(2000.))
                                .child(
                                    Editor::new(&self.editor)
                                        .bordered(false)
                                        .h(gpui_kit::relative(1.))
                                        .aria_label(tr!("query.editor")),
                                ),
                        )
                        .child(
                            resizable_panel()
                                .size_range(px(80.)..px(4000.))
                                .child(self.render_results(cx)),
                        ),
                ),
            )
    }
}

#[cfg(test)]
impl QueryTab {
    pub fn editor(&self) -> &Entity<EditorState> {
        &self.editor
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    pub fn result_table(&self) -> Option<&Entity<TableState<Grid>>> {
        self.results.get(self.selected).map(|result| &result.table)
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
