//! A tab for browsing one table or view: its data, structure and SQL.

use std::rc::Rc;

use anyhow::Result;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, WeakEntity, Window,
    component::{
        ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _,
        WindowExt as _,
        alert::Alert,
        button::{Button, ButtonVariant, ButtonVariants as _},
        h_flex,
        input::{Editor, EditorState, Input, InputEvent, InputState},
        menu::DropdownMenu as _,
        resizable::{h_resizable, resizable_panel},
        spinner::Spinner,
        tab::{Tab, TabBar},
        table::{DataTable, TableEvent, TableSelection, TableState},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px,
};
use rusqlite::types::Value;

use super::{
    CopyCell, CopyRow, DeleteRow, EditCell, Refresh, TABLE_CONTEXT, ToggleRowPanel,
    edit_dialog::{EditDialog, Saved, sql_preview},
    export_with_prompt,
    grid::{self, Grid},
    insert_dialog::InsertDialog,
    notify_error,
    row_panel::row_panel,
    with_reader,
};
use crate::db::{
    CancelToken, Database,
    edit::Edit,
    export::{Format, Source},
    query::{self, Browse, Direction, PAGE_SIZE, Page},
    schema::TableInfo,
    value::{Cell, format_count},
};
use crate::i18n::{tr, tr_count};

/// What the workspace needs to know about.
pub enum TabEvent {
    /// This tab changed the data or the schema.
    DataChanged,
}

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

pub struct TableTab {
    database: Database,
    name: String,
    /// Loaded with the first page and refreshed on every load.
    info: Option<TableInfo>,
    section: Section,
    browse: Browse,
    page: usize,
    keys: Vec<Vec<Value>>,
    total: Option<u64>,
    counting: bool,
    /// The rows D1 had to scan for this page.
    rows_read: Option<u64>,
    loading: bool,
    /// A refresh the user did not ask for just now, so it stays out of the way.
    refreshing: bool,
    error: Option<SharedString>,
    show_row: bool,

    table: Entity<TableState<Grid>>,
    structure: Entity<TableState<Grid>>,
    sql: Entity<EditorState>,
    search: Entity<InputState>,
    filter: Entity<InputState>,

    cancel: CancelToken,
    load_task: Task<()>,
    count_task: Task<()>,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<TabEvent> for TableTab {}

impl Focusable for TableTab {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Drop for TableTab {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl TableTab {
    pub fn new(
        database: Database,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let owner = cx.entity().downgrade();
        let grid = Grid::new(|| tr!("table.no_rows"))
            .menu_target(focus_handle.clone())
            .on_sort(move |column, direction, window, cx| {
                _ = owner.update(cx, |this, cx| this.sort(column, direction, window, cx));
            });
        let table = grid::new_table(grid, window, cx);
        let structure = grid::new_table(Grid::new(|| tr!("table.no_columns")), window, cx);
        let sql = cx.new(|cx| EditorState::new(window, cx).language("sql"));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr!("table.search")));
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(tr!("table.filter")));

        let subscriptions = vec![
            cx.subscribe_in(&search, window, Self::on_filter_input),
            cx.subscribe_in(&filter, window, Self::on_filter_input),
            cx.subscribe_in(&table, window, |this, _, event, window, cx| match event {
                TableEvent::DoubleClickedCell(..) => this.edit_cell(window, cx),
                TableEvent::SelectCell(..)
                | TableEvent::SelectRow(_)
                | TableEvent::ClearSelection => cx.notify(),
                _ => {}
            }),
        ];

        let mut this = Self {
            database,
            name,
            info: None,
            section: Section::Data,
            browse: Browse::default(),
            page: 0,
            keys: vec![],
            total: None,
            counting: false,
            rows_read: None,
            loading: false,
            refreshing: false,
            error: None,
            show_row: false,
            table,
            structure,
            sql,
            search,
            filter,
            cancel: CancelToken::default(),
            load_task: Task::ready(()),
            count_task: Task::ready(()),
            focus_handle,
            _subscriptions: subscriptions,
        };
        this.refresh(window, cx);
        this
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn focus_table(&self, window: &mut Window, cx: &mut App) {
        self.table.focus_handle(cx).focus(window, cx);
    }

    pub fn set_database(
        &mut self,
        database: Database,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.database = database;
        self.refresh(window, cx);
    }

    /// Updates the texts that are not looked up on every render.
    pub fn language_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for (input, text) in [
            (&self.search, tr!("table.search")),
            (&self.filter, tr!("table.filter")),
        ] {
            input.update(cx, |input, cx| input.set_placeholder(text, window, cx));
        }
        if let Some(info) = self.info.clone() {
            self.show_structure(&info, window, cx);
        }
        cx.notify();
    }

    fn editable(&self) -> bool {
        !self.database.read_only() && self.info.as_ref().is_some_and(TableInfo::is_editable)
    }

    fn on_filter_input(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let submitted = matches!(event, InputEvent::PressEnter { .. });
        // Clearing a box applies at once, without pressing Enter.
        let cleared = matches!(event, InputEvent::Change) && input.read(cx).value().is_empty();
        if !submitted && !cleared {
            return;
        }
        let search = self.search.read(cx).value().to_string();
        let filter = self.filter.read(cx).value().to_string();
        if self.browse.search == search && self.browse.filter == filter && !submitted {
            return;
        }
        self.browse.search = search;
        self.browse.filter = filter;
        self.page = 0;
        self.refresh(window, cx);
    }

    fn sort(
        &mut self,
        column: usize,
        direction: Option<Direction>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = self
            .info
            .as_ref()
            .and_then(|info| info.columns.get(column))
            .map(|column| column.name.clone());
        self.browse.sort = name.zip(direction);
        self.page = 0;
        self.load(false, window, cx);
    }

    fn go_to(&mut self, page: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.page = page;
        self.load(false, window, cx);
    }

    /// Reloads this page and counts the rows again.
    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load(true, window, cx);
    }

    /// Reloads this page, but only touches the table if something changed. The
    /// task ends when that is done.
    pub fn refresh_quietly(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        // Starting again would cancel work that is slower than the interval.
        if self.loading || self.refreshing || self.counting {
            return Task::ready(());
        }
        self.start_loading(true, true, window, cx)
    }

    fn load(&mut self, recount: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.load_task = self.start_loading(recount, false, window, cx);
    }

    fn start_loading(
        &mut self,
        recount: bool,
        quiet: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        // An unfinished count is cancelled too, so it has to run again.
        let recount = recount || self.total.is_none();
        self.cancel.cancel();
        self.cancel = CancelToken::default();
        self.counting = false;
        self.loading = !quiet;
        self.refreshing = quiet;
        if !quiet {
            if recount {
                self.total = None;
            }
            self.table.update(cx, |table, _| {
                table.delegate_mut().set_loading(self.info.is_none());
            });
            cx.notify();
        }

        let database = self.database.clone();
        let name = self.name.clone();
        let browse = self.browse.clone();
        let page = self.page;
        let cancel = self.cancel.clone();
        let replaced = cancel.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    with_reader(&database, &cancel, |session| {
                        let info = TableInfo::load(session, &name)?;
                        let page = query::load_page(session, &info, &browse, page)?;
                        Ok((info, page))
                    })
                })
                .await;
            // A newer load cancelled this one and shows its own result.
            if replaced.is_cancelled() {
                return;
            }
            _ = this.update_in(cx, |this, window, cx| {
                this.loaded(result, recount, quiet, window, cx);
            });
        })
    }

    fn loaded(
        &mut self,
        result: Result<(TableInfo, Page)>,
        recount: bool,
        quiet: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.loading = false;
        self.refreshing = false;
        cx.notify();
        let (info, page) = match result {
            Ok(loaded) => loaded,
            Err(error) => {
                self.error = Some(crate::db::message(&error).into());
                self.table.update(cx, |table, cx| {
                    table.delegate_mut().set_loading(false);
                    cx.notify();
                });
                return;
            }
        };
        self.rows_read = page.rows_read;
        let shown = page.rows.len();
        let unchanged = self.error.is_none()
            && self.info.as_ref() == Some(&info)
            && self.keys == page.keys
            && self.table.read(cx).delegate().rows() == page.rows;
        if quiet && unchanged {
            // Other pages can still have changed.
            if shown == PAGE_SIZE && self.database.remote().is_none() {
                self.count(window, cx);
            }
            return;
        }
        self.error = None;
        // After an edit, the user stays on the same row.
        let same_row = grid::selected_row(self.table.read(cx)).is_some_and(|row| {
            let key = page.keys.get(row);
            key.is_some() && key == self.keys.get(row)
        });
        self.keys = page.keys;
        if self.info.as_ref() != Some(&info) {
            self.show_structure(&info, window, cx);
            self.info = Some(info);
        }
        let columns = self.info.iter().flat_map(|info| &info.columns);
        let columns: Vec<_> = columns.map(|column| column.name.clone().into()).collect();
        let sort = self.browse.sort.as_ref().and_then(|(name, direction)| {
            let ix = columns
                .iter()
                .position(|column: &SharedString| column == name)?;
            Some((ix, *direction))
        });
        let editable = self.editable();
        let filtered = self.browse.is_filtered();
        self.table.update(cx, |table, cx| {
            let grid = table.delegate_mut();
            grid.set_loading(false);
            grid.set_editable(editable);
            grid.set_sort(sort);
            grid.set_empty_message(if filtered {
                || tr!("table.no_match")
            } else {
                || tr!("table.no_rows")
            });
            grid.set_data(columns, page.rows);
            table.refresh(cx);
            if !same_row {
                table.clear_selection(cx);
                if !quiet {
                    table.scroll_to_row(0, cx);
                }
            }
        });
        if !recount {
            return;
        }
        if shown < PAGE_SIZE && (shown > 0 || self.page == 0) {
            // The last page tells how many rows there are.
            self.total = Some((self.page * PAGE_SIZE + shown) as u64);
        } else if self.database.remote().is_none() {
            self.count(window, cx);
        } else {
            // Counting makes D1 read, and bill, the whole table, so there it
            // waits until the user asks.
            self.total = None;
        }
    }

    fn count(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(info) = self.info.clone() else {
            return;
        };
        self.counting = true;
        cx.notify();
        let database = self.database.clone();
        let browse = self.browse.clone();
        // The same token: the next load stops this count as well.
        let cancel = self.cancel.clone();
        self.count_task = cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    with_reader(&database, &cancel, |session| {
                        query::count_rows(session, &info, &browse)
                    })
                })
                .await;
            _ = this.update_in(cx, |this, window, cx| {
                this.counting = false;
                cx.notify();
                let Ok(total) = result else {
                    return;
                };
                this.total = Some(total);
                // The last row on this page may just have been deleted.
                let last = last_page(total);
                if this.page > last {
                    this.go_to(last, window, cx);
                }
            });
        });
    }

    fn show_structure(&mut self, info: &TableInfo, window: &mut Window, cx: &mut Context<Self>) {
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
        self.structure.update(cx, |table, cx| {
            table
                .delegate_mut()
                .set_data(columns.map(SharedString::from).to_vec(), rows);
            table.refresh(cx);
        });
        self.sql.update(cx, |editor, cx| {
            editor.set_value(info.sql.clone(), window, cx);
        });
    }

    /// Called after a change has been saved.
    fn saved(cx: &Context<Self>) -> Saved {
        let this: WeakEntity<Self> = cx.entity().downgrade();
        Rc::new(move |window, cx| {
            _ = this.update(cx, |this, cx| {
                this.refresh(window, cx);
                this.focus_table(window, cx);
                cx.emit(TabEvent::DataChanged);
            });
        })
    }

    fn edit_cell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (row, column) = match self.table.read(cx).selection() {
            TableSelection::Cell(row, column) => (row, column),
            // Up and down select a row; Enter then moves into its first cell.
            TableSelection::Row(row) => {
                self.table
                    .update(cx, |table, cx| table.set_selected_cell(row, 0, cx));
                return;
            }
            _ => return,
        };
        if !self.editable() {
            // Cells that are cut off can still be read in the row panel.
            self.show_row = true;
            cx.notify();
            return;
        }
        let (Some(info), Some(key), Some(cell)) = (
            self.info.clone(),
            self.keys.get(row).cloned(),
            self.table.read(cx).delegate().cell(row, column).cloned(),
        ) else {
            return;
        };
        let Some(column) = info.columns.get(column).cloned() else {
            return;
        };
        if column.generated {
            let error = anyhow::anyhow!(tr!("error.generated_column", name = column.name));
            notify_error(&error, window, cx);
            return;
        }
        let saved = Self::saved(cx);
        EditDialog::open(
            self.database.clone(),
            info,
            key,
            column,
            &cell,
            saved,
            window,
            cx,
        );
    }

    fn insert_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(info) = self.info.as_ref().filter(|_| self.editable()) {
            let saved = Self::saved(cx);
            InsertDialog::open(self.database.clone(), info, saved, window, cx);
        }
    }

    fn delete_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editable() {
            return;
        }
        let row = grid::selected_row(self.table.read(cx));
        let (Some(info), Some(key)) = (
            self.info.as_ref(),
            row.and_then(|row| self.keys.get(row)).cloned(),
        ) else {
            return;
        };
        let Ok(edit) = Edit::delete(info, key) else {
            return;
        };
        let title = tr!("table.delete_title", table = self.name);
        let database = self.database.clone();
        let saved = Self::saved(cx);
        window.open_alert_dialog(cx, move |alert, _, cx| {
            let edit = edit.clone();
            let database = database.clone();
            let saved = saved.clone();
            alert
                .title(title.clone())
                .description(
                    v_flex()
                        .gap_2()
                        .child(tr!("table.delete_warning"))
                        .child(sql_preview(edit.preview(), cx)),
                )
                .confirm()
                .cancel_text(tr!("common.cancel"))
                .ok_text(tr!("table.delete"))
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, window, cx| {
                    let edit = edit.clone();
                    let database = database.clone();
                    let saved = saved.clone();
                    window
                        .spawn(cx, async move |cx| {
                            let result = cx
                                .background_spawn(
                                    async move { edit.apply(&mut database.connect()?) },
                                )
                                .await;
                            _ = cx.update(|window, cx| match result {
                                Ok(()) => saved(window, cx),
                                Err(error) => notify_error(&error, window, cx),
                            });
                        })
                        .detach();
                    true
                })
        });
    }

    pub fn export(&mut self, format: Format, window: &mut Window, cx: &mut Context<Self>) {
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
        export_with_prompt(
            &self.database,
            source,
            format,
            move |export| export(&database.reader()?),
            window,
            cx,
        )
        .detach();
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let data = self.section == Section::Data;
        let editable = self.editable();
        let selected = grid::selected_row(self.table.read(cx)).is_some();
        let export = cx.entity().downgrade();
        h_flex()
            .px_2()
            .py_1()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                TabBar::new("sections")
                    .segmented()
                    .small()
                    .children(Section::ALL.map(|section| Tab::new().label(section.label())))
                    .selected_index(
                        Section::ALL
                            .iter()
                            .position(|section| *section == self.section)
                            .unwrap_or_default(),
                    )
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        this.section = Section::ALL[*ix];
                        cx.notify();
                    })),
            )
            .when(data, |this| {
                this.child(
                    div().w(px(200.)).min_w(px(100.)).child(
                        Input::new(&self.search)
                            .id("search")
                            .small()
                            .cleanable(true)
                            .prefix(Icon::new(IconName::Search).small()),
                    ),
                )
                .child(
                    div().flex_1().min_w(px(120.)).child(
                        Input::new(&self.filter)
                            .id("filter")
                            .small()
                            .cleanable(true)
                            .prefix(Icon::new(gpui_kit::assets::IconName::Funnel).small()),
                    ),
                )
                .child(
                    Button::new("insert-row")
                        .ghost()
                        .small()
                        .icon(IconName::Plus)
                        .tooltip(tr!("table.insert_row"))
                        .disabled(!editable)
                        .on_click(cx.listener(|this, _, window, cx| this.insert_row(window, cx))),
                )
                .child(
                    Button::new("delete-row")
                        .ghost()
                        .small()
                        .icon(gpui_kit::assets::IconName::Trash)
                        .tooltip(tr!("table.delete_row"))
                        .disabled(!editable || !selected)
                        .on_click(cx.listener(|this, _, window, cx| this.delete_row(window, cx))),
                )
                .child(
                    Button::new("export")
                        .ghost()
                        .small()
                        .icon(gpui_kit::assets::IconName::Download)
                        .tooltip(tr!("table.export"))
                        .disabled(self.info.is_none())
                        .dropdown_menu(move |menu, _, _| {
                            Format::ALL.into_iter().fold(menu, |menu, format| {
                                let export = export.clone();
                                menu.item(
                                    gpui_kit::component::menu::PopupMenuItem::new(tr!(
                                        "common.export_to",
                                        format = format.label()
                                    ))
                                    .on_click(
                                        move |_, window, cx| {
                                            _ = export.update(cx, |this, cx| {
                                                this.export(format, window, cx);
                                            });
                                        },
                                    ),
                                )
                            })
                        }),
                )
                .child(
                    Button::new("row-panel-toggle")
                        .ghost()
                        .small()
                        .icon(IconName::PanelRight)
                        .tooltip(tr!("common.row_panel"))
                        .selected(self.show_row)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.show_row = !this.show_row;
                            cx.notify();
                        })),
                )
            })
            .when(!data, |this| this.child(div().flex_1()))
            .child(
                Button::new("refresh")
                    .ghost()
                    .small()
                    .icon(IconName::RefreshCw)
                    .tooltip_with_action(tr!("table.refresh"), &Refresh, None)
                    .on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx))),
            )
    }

    fn render_pager(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.table.read(cx).delegate().rows().len();
        let last = self.total.map(last_page);
        let has_next = match last {
            Some(last) => self.page < last,
            None => shown == PAGE_SIZE,
        };
        h_flex()
            .px_2()
            .py_1()
            .gap_1()
            .border_t_1()
            .border_color(cx.theme().border)
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(div().id("page-range").child(page_label(
                self.page,
                shown,
                self.total,
                self.counting,
            )))
            .when(
                self.total.is_none() && !self.counting && !self.loading,
                |this| {
                    this.child(
                        Button::new("count-rows")
                            .ghost()
                            .xsmall()
                            .label(tr!("table.count"))
                            .on_click(cx.listener(|this, _, window, cx| this.count(window, cx))),
                    )
                },
            )
            .when_some(self.rows_read, |this, rows| {
                this.child(format!("· {}", tr_count!("count.read", rows)))
            })
            .when(self.loading, |this| this.child(Spinner::new().small()))
            .child(div().flex_1())
            .child(
                Button::new("previous-page")
                    .ghost()
                    .small()
                    .icon(IconName::ChevronLeft)
                    .tooltip(tr!("table.previous_page"))
                    .disabled(self.page == 0)
                    .on_click(
                        cx.listener(|this, _, window, cx| this.go_to(this.page - 1, window, cx)),
                    ),
            )
            .child(match last {
                Some(last) => format!(
                    "{} / {}",
                    format_count(self.page as u64 + 1),
                    format_count(last as u64 + 1)
                ),
                None => format_count(self.page as u64 + 1),
            })
            .child(
                Button::new("next-page")
                    .ghost()
                    .small()
                    .icon(IconName::ChevronRight)
                    .tooltip(tr!("table.next_page"))
                    .disabled(!has_next)
                    .on_click(
                        cx.listener(|this, _, window, cx| this.go_to(this.page + 1, window, cx)),
                    ),
            )
    }

    fn render_data(&self, cx: &mut Context<Self>) -> AnyElement {
        let table = DataTable::new(&self.table)
            .small()
            .stripe(true)
            .bordered(false)
            .accessibility_label(self.name.clone());
        v_flex()
            .size_full()
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable("table-and-row")
                        .child(resizable_panel().child(table))
                        .child(
                            resizable_panel()
                                .size(px(300.))
                                .size_range(px(200.)..px(700.))
                                .visible(self.show_row)
                                .child({
                                    let table = self.table.read(cx);
                                    row_panel(table.delegate(), grid::selected_row(table), cx)
                                }),
                        ),
                ),
            )
            .child(self.render_pager(cx))
            .into_any_element()
    }

    fn render_structure(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let mono = cx.theme().mono_font_family.clone();
        let list = |title: String, empty: String, lines: Vec<String>| {
            v_flex()
                .gap_1()
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .child(title),
                )
                .when(lines.is_empty(), |this| {
                    this.child(div().text_sm().text_color(muted).child(empty))
                })
                .children(
                    lines
                        .into_iter()
                        .map(|line| div().text_sm().font_family(mono.clone()).child(line)),
                )
        };
        let info = self.info.as_ref();
        let indexes = info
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
        let foreign_keys = info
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
        v_flex()
            .size_full()
            .child(
                div().flex_1().min_h_0().child(
                    DataTable::new(&self.structure)
                        .small()
                        .stripe(true)
                        .bordered(false)
                        .accessibility_label(tr!("structure.label")),
                ),
            )
            .child(
                v_flex()
                    .id("structure-details")
                    .max_h(px(260.))
                    .overflow_y_scroll()
                    .p_3()
                    .gap_4()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(list(
                        tr!("structure.indexes"),
                        tr!("structure.no_indexes"),
                        indexes,
                    ))
                    .child(list(
                        tr!("structure.relations"),
                        tr!("structure.no_relations"),
                        foreign_keys,
                    )),
            )
            .into_any_element()
    }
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

impl Render for TableTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match self.section {
            Section::Data => self.render_data(cx),
            Section::Structure => self.render_structure(cx),
            Section::Sql => Editor::new(&self.sql)
                .readonly(true)
                .bordered(false)
                .h(gpui_kit::relative(1.))
                .aria_label(tr!("common.object_sql"))
                .into_any_element(),
        };
        v_flex()
            .size_full()
            .key_context(TABLE_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &CopyCell, _, cx| grid::copy_cell(&this.table, cx)))
            .on_action(cx.listener(|this, _: &CopyRow, _, cx| grid::copy_row(&this.table, cx)))
            .on_action(cx.listener(|this, _: &EditCell, window, cx| this.edit_cell(window, cx)))
            .on_action(cx.listener(|this, _: &DeleteRow, window, cx| this.delete_row(window, cx)))
            .on_action(cx.listener(|this, _: &Refresh, window, cx| this.refresh(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleRowPanel, _, cx| {
                this.show_row = !this.show_row;
                cx.notify();
            }))
            .child(self.render_toolbar(cx))
            .when_some(self.error.clone(), |this, error| {
                this.child(
                    div()
                        .p_2()
                        .child(Alert::error("table-error", error).title(tr!("table.load_failed"))),
                )
            })
            .child(div().flex_1().min_h_0().child(content))
    }
}

#[cfg(test)]
impl TableTab {
    pub fn structure(&self) -> &Entity<TableState<Grid>> {
        &self.structure
    }

    pub fn table(&self) -> &Entity<TableState<Grid>> {
        &self.table
    }

    pub fn total(&self) -> Option<u64> {
        self.total
    }

    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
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
