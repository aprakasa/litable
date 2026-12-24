//! The main window: sidebar, tabs and the life cycle of the open database.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, Result};
use gpui_kit::{
    AnyElement, App, AppContext as _, AsyncWindowContext, Context, Entity, ExternalPaths,
    FocusHandle, Focusable, InteractiveElement as _, IntoElement, ParentElement as _,
    PathPromptOptions, Render, ScrollHandle, SharedString, Styled as _, Subscription, Task,
    WeakEntity, Window,
    component::{
        ActiveTheme as _, Disableable as _, Icon, IconName, IndexPath, Selectable as _,
        Sizable as _, Theme, ThemeMode, TitleBar, WindowExt as _,
        button::{Button, ButtonVariant, ButtonVariants as _},
        h_flex,
        input::{Editor, EditorState},
        list::{List, ListEvent, ListState},
        menu::{DropdownMenu as _, PopupMenuItem},
        resizable::{h_resizable, resizable_panel},
        status_bar::StatusBar,
        tab::{Tab, TabBar},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px,
};

use super::{
    CloseTab, ConnectD1, NewDatabase, NewQuery, NextTab, OpenDatabase, PreviousTab, Refresh,
    completion::SharedSchema,
    d1_dialog::D1Dialog,
    notify_error, object_icon,
    query_tab::QueryTab,
    sidebar::Sidebar,
    table_tab::{TabEvent, TableTab},
};
use crate::i18n::{self, Language, tr, tr_count};
use crate::{
    db::{
        ChangeWatch, Database,
        d1::{Address, Remote},
        schema::{ObjectKind, Schema},
        value::{format_bytes, quote_identifier},
    },
    secrets,
    settings::Settings,
};

/// The file name comes first, because a long path gets cut off.
fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

fn folder(path: &Path) -> String {
    path.parent()
        .map(|folder| folder.display().to_string())
        .unwrap_or_default()
}

enum TabView {
    Table(Entity<TableTab>),
    Query(Entity<QueryTab>),
    /// The SQL that created an index or trigger.
    Definition(Entity<EditorState>),
}

struct WorkspaceTab {
    id: u64,
    title: SharedString,
    icon: gpui_kit::assets::IconName,
    view: TabView,
    _subscription: Option<Subscription>,
}

/// How often the open table can be refreshed, in seconds.
const REFRESH_INTERVALS: [u64; 4] = [5, 10, 30, 60];
/// The automatic refresh reads D1 at least this often, in seconds, even when
/// nothing seems to have changed.
const FULL_REFRESH: u64 = 60;

pub struct Workspace {
    database: Option<Database>,
    file_size: Option<u64>,
    schema: SharedSchema,
    sidebar: Entity<ListState<Sidebar>>,
    tabs: Vec<WorkspaceTab>,
    active: usize,
    tab_scroll: ScrollHandle,
    next_id: u64,
    next_query: usize,
    opening: bool,
    schema_task: Task<()>,
    /// Seconds between automatic refreshes. Off for every newly opened database,
    /// because Cloudflare bills them.
    auto_refresh: Option<u64>,
    auto_refresh_task: Task<()>,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let sidebar = cx.new(|cx| ListState::new(Sidebar::default(), window, cx).searchable(true));
        let subscription = cx.subscribe_in(&sidebar, window, |this, _, event, window, cx| {
            if let ListEvent::Confirm(ix) = event {
                this.open_object(*ix, window, cx);
            }
        });
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);

        let this = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            this.update(cx, |this, cx| this.should_close(window, cx))
                .unwrap_or(true)
        });

        Self {
            database: None,
            file_size: None,
            schema: Default::default(),
            sidebar,
            tabs: vec![],
            active: 0,
            tab_scroll: ScrollHandle::new(),
            next_id: 0,
            next_query: 1,
            opening: false,
            schema_task: Task::ready(()),
            auto_refresh: None,
            auto_refresh_task: Task::ready(()),
            focus_handle,
            _subscriptions: vec![subscription],
        }
    }

    // --- Opening databases ---

    fn prompt_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr!("workspace.open_button").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = paths.await;
            _ = this.update_in(cx, |this, window, cx| match result {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.into_iter().next() {
                        this.open_path(path, window, cx);
                    }
                }
                Ok(Err(error)) => notify_error(&error, window, cx),
                _ => {}
            });
        })
        .detach();
    }

    fn prompt_create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let directory = self
            .database
            .as_ref()
            .and_then(|database| database.path()?.parent())
            .map(Path::to_path_buf)
            .or_else(dirs::document_dir)
            .unwrap_or_default();
        let path = cx.prompt_for_new_path(&directory, Some("database.db"));
        cx.spawn_in(window, async move |this, cx| {
            let result = path.await;
            _ = this.update_in(cx, |this, window, cx| match result {
                Ok(Ok(Some(path))) => {
                    this.open_with(move || Database::create(path), None, window, cx);
                }
                Ok(Err(error)) => notify_error(&error, window, cx),
                _ => {}
            });
        })
        .detach();
    }

    pub fn open_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let missing = (!path.exists()).then(|| path.clone());
        self.open_with(move || Database::open(path, false), missing, window, cx);
    }

    fn prompt_d1(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let chosen = move |remote: Remote, window: &mut Window, cx: &mut App| {
            _ = this.update(cx, |this, cx| {
                this.open_with(move || Ok(Database::d1(remote)), None, window, cx);
            });
        };
        D1Dialog::open(std::rc::Rc::new(chosen), window, cx);
    }

    /// Opens a D1 database from the recent list with the saved token.
    fn open_d1(&mut self, address: Address, window: &mut Window, cx: &mut Context<Self>) {
        let open = move || {
            let token = secrets::load(&address.account)?.with_context(|| tr!("d1.no_token"))?;
            Ok(Database::d1(Remote { address, token }))
        };
        self.open_with(open, None, window, cx);
    }

    /// `forget` is removed from the recent list if this fails.
    fn open_with(
        &mut self,
        open: impl FnOnce() -> Result<Database> + Send + 'static,
        forget: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.opening {
            return;
        }
        if self.has_busy_query(cx) {
            let error = anyhow::anyhow!(tr!("error.busy_open"));
            notify_error(&error, window, cx);
            return;
        }
        self.opening = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let database = open()?;
                    let schema = Schema::load(&database.reader()?)?;
                    Ok((database, schema))
                })
                .await;
            _ = this.update_in(cx, |this, window, cx| {
                this.opening = false;
                match result {
                    Ok((database, schema)) => this.opened(database, schema, window, cx),
                    Err(error) => {
                        if let Some(path) = forget {
                            Settings::update(cx, |settings| settings.forget_database(&path));
                        }
                        notify_error(&error, window, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn opened(
        &mut self,
        database: Database,
        schema: Schema,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remember_drafts(cx);
        self.tabs.clear();
        self.active = 0;
        self.next_query = 1;
        self.set_auto_refresh(None, window, cx);
        Settings::update(cx, |settings| {
            if let Some(path) = database.path() {
                settings.remember_database(path);
            }
            if let Some(remote) = database.remote() {
                settings.remember_d1(&remote.address);
            }
        });
        window.set_window_title(&format!("{} — Litable", database.name()));
        self.database = Some(database);
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_selected_index(None, window, cx);
        });
        self.set_schema(schema, window, cx);
        self.focus_active(window, cx);
    }

    fn set_schema(&mut self, schema: Schema, window: &mut Window, cx: &mut Context<Self>) {
        self.file_size = self
            .database
            .as_ref()
            .and_then(|database| std::fs::metadata(database.path()?).ok())
            .map(|metadata| metadata.len());
        *self.schema.borrow_mut() = schema.clone();
        self.sidebar.update(cx, |sidebar, cx| {
            // The object may have moved to another place in the list.
            let selected = sidebar
                .selected_index()
                .and_then(|ix| sidebar.delegate().object(ix))
                .map(|object| object.name.clone());
            sidebar.delegate_mut().set_schema(schema);
            let selected = selected.and_then(|name| sidebar.delegate().find(&name));
            sidebar.set_selected_index(selected, window, cx);
            cx.notify();
        });
        cx.notify();
    }

    fn reload_schema(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(database) = self.database.clone() else {
            return;
        };
        self.schema_task = cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move { Schema::load(&database.reader()?) })
                .await;
            _ = this.update_in(cx, |this, window, cx| match result {
                Ok(schema) => {
                    if *this.schema.borrow() != schema {
                        this.set_schema(schema, window, cx);
                    }
                }
                Err(error) => notify_error(&error, window, cx),
            });
        });
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reload_schema(window, cx);
        self.refresh_tables(None, window, cx);
    }

    /// Neither files nor D1 report changes made elsewhere, so this looks for them
    /// regularly: in the list of tables and in the table that is open. Queries
    /// are not repeated.
    pub fn set_auto_refresh(
        &mut self,
        seconds: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.auto_refresh = seconds;
        self.auto_refresh_task = Task::ready(());
        cx.notify();
        let Some(seconds) = seconds else {
            return;
        };
        self.auto_refresh_task = cx.spawn_in(window, async move |this, cx| {
            let mut watch: Option<ChangeWatch> = None;
            let mut since_read = 0;
            let mut read_tab = None;
            loop {
                let Ok(target) = this.update_in(cx, |this, window, cx| {
                    // A dialog may be about to change the row it was opened for.
                    let idle = !window.has_active_dialog(cx);
                    let database = this.database.clone().filter(|_| idle)?;
                    Some((database, this.tabs.get(this.active).map(|tab| tab.id)))
                }) else {
                    return;
                };
                if let Some((database, tab)) = target {
                    let mut unchanged = false;
                    if since_read < FULL_REFRESH && tab == read_tab {
                        let database = database.clone();
                        let look = cx.background_spawn(async move {
                            let changed = match (&mut watch, database.reader()) {
                                (Some(watch), Ok(session)) => watch.changed(&session),
                                _ => true,
                            };
                            (watch, changed)
                        });
                        let (looked, changed) = look.await;
                        watch = looked;
                        unchanged = !changed;
                    }
                    if !unchanged {
                        if !Self::refresh_open(&this, database.clone(), cx).await {
                            return;
                        }
                        // Last, because reading can move the count as well.
                        watch = cx
                            .background_spawn(async move {
                                ChangeWatch::start(&database.reader().ok()?)
                            })
                            .await;
                        since_read = 0;
                        read_tab = tab;
                    }
                }
                cx.background_executor()
                    .timer(Duration::from_secs(seconds))
                    .await;
                since_read += seconds;
            }
        });
    }

    /// Reads the list of tables and the open table again. Returns `false` when
    /// that failed and the automatic refresh has to stop.
    async fn refresh_open(
        this: &WeakEntity<Self>,
        database: Database,
        cx: &mut AsyncWindowContext,
    ) -> bool {
        let schema = cx
            .background_spawn(async move { Schema::load(&database.reader()?) })
            .await;
        let table = this.update_in(cx, |this, window, cx| match schema {
            Ok(schema) => {
                if *this.schema.borrow() != schema {
                    this.set_schema(schema, window, cx);
                }
                let tab = this.tabs.get(this.active).map(|tab| &tab.view);
                Some(match tab {
                    Some(TabView::Table(table)) => {
                        table.update(cx, |table, cx| table.refresh_quietly(window, cx))
                    }
                    _ => Task::ready(()),
                })
            }
            // Trying again would only repeat the message.
            Err(error) => {
                this.auto_refresh = None;
                cx.notify();
                notify_error(&error.context(tr!("refresh.stopped")), window, cx);
                None
            }
        });
        match table {
            Ok(Some(table)) => {
                table.await;
                true
            }
            _ => false,
        }
    }

    fn refresh_tables(&mut self, except: Option<u64>, window: &mut Window, cx: &mut Context<Self>) {
        for tab in &self.tabs {
            if let TabView::Table(table) = &tab.view
                && Some(tab.id) != except
            {
                table.update(cx, |table, cx| table.refresh(window, cx));
            }
        }
    }

    pub fn toggle_read_only(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(database) = &self.database else {
            return;
        };
        if self.has_busy_query(cx) {
            let error = anyhow::anyhow!(tr!("error.busy_mode"));
            notify_error(&error, window, cx);
            return;
        }
        let database = database.with_read_only(!database.read_only());
        for tab in &self.tabs {
            match &tab.view {
                TabView::Table(table) => table.update(cx, |table, cx| {
                    table.set_database(database.clone(), window, cx);
                }),
                TabView::Query(query) => {
                    query.update(cx, |query, cx| query.set_database(database.clone(), cx));
                }
                TabView::Definition(_) => {}
            }
        }
        self.database = Some(database);
        cx.notify();
    }

    pub fn set_language(
        &mut self,
        language: Language,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        i18n::set_current(language);
        Settings::update(cx, |settings| settings.language = language);
        for tab in &self.tabs {
            if let TabView::Table(table) = &tab.view {
                table.update(cx, |table, cx| table.language_changed(window, cx));
            }
        }
        window.refresh();
    }

    // --- Tabs ---

    fn open_object(&mut self, ix: IndexPath, window: &mut Window, cx: &mut Context<Self>) {
        let object = self.sidebar.read(cx).delegate().object(ix).cloned();
        let (Some(object), Some(database)) = (object, self.database.clone()) else {
            return;
        };
        let title = SharedString::from(object.name.clone());
        let icon = object_icon(object.kind);
        // Object names are unique, so the same icon and title mean the same object.
        let existing = self.tabs.iter().position(|tab| {
            !matches!(tab.view, TabView::Query(_)) && tab.title == title && tab.icon == icon
        });
        if let Some(ix) = existing {
            self.activate(ix, window, cx);
            return;
        }
        if object.kind.has_rows() {
            let table = cx.new(|cx| TableTab::new(database, object.name, window, cx));
            let id = self.next_id;
            let subscription = cx.subscribe_in(
                &table,
                window,
                move |this, _, event, window, cx| match event {
                    TabEvent::DataChanged => this.data_changed(id, window, cx),
                },
            );
            self.add_tab(
                title,
                icon,
                TabView::Table(table),
                Some(subscription),
                window,
                cx,
            );
        } else {
            let editor = cx.new(|cx| {
                EditorState::new(window, cx)
                    .language("sql")
                    .default_value(object.sql)
            });
            self.add_tab(title, icon, TabView::Definition(editor), None, window, cx);
        }
    }

    pub fn new_query(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(database) = self.database.clone() else {
            return;
        };
        let schema = self.schema.clone();
        let query = cx.new(|cx| QueryTab::new(database, text, schema, window, cx));
        let id = self.next_id;
        let subscription =
            cx.subscribe_in(
                &query,
                window,
                move |this, _, event, window, cx| match event {
                    TabEvent::DataChanged => this.data_changed(id, window, cx),
                },
            );
        let title = tr!("workspace.query_title", number = self.next_query).into();
        self.next_query += 1;
        self.add_tab(
            title,
            gpui_kit::assets::IconName::SquareTerminal,
            TabView::Query(query),
            Some(subscription),
            window,
            cx,
        );
    }

    /// A new query that starts with a SELECT for the table being viewed.
    fn new_query_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = match self.tabs.get(self.active).map(|tab| &tab.view) {
            Some(TabView::Table(table)) => format!(
                "SELECT * FROM {} LIMIT 100;",
                quote_identifier(table.read(cx).name())
            ),
            _ => String::new(),
        };
        self.new_query(text, window, cx);
    }

    fn add_tab(
        &mut self,
        title: SharedString,
        icon: gpui_kit::assets::IconName,
        view: TabView,
        subscription: Option<Subscription>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tabs.push(WorkspaceTab {
            id: self.next_id,
            title,
            icon,
            view,
            _subscription: subscription,
        });
        self.next_id += 1;
        self.activate(self.tabs.len() - 1, window, cx);
    }

    fn data_changed(&mut self, source: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.reload_schema(window, cx);
        self.refresh_tables(Some(source), window, cx);
    }

    /// Shows a tab and scrolls to it.
    fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.tab_scroll.scroll_to_item(ix);
        self.select_tab(ix, window, cx);
    }

    fn select_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.active = ix;
        self.focus_active(window, cx);
        cx.notify();
    }

    fn focus_active(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.tabs.get(self.active).map(|tab| &tab.view) {
            Some(TabView::Table(table)) => {
                let table = table.clone();
                table.update(cx, |table, cx| table.focus_table(window, cx));
            }
            Some(TabView::Query(query)) => {
                let query = query.clone();
                query.update(cx, |query, cx| query.focus_editor(window, cx));
            }
            _ => self.focus_handle.focus(window, cx),
        }
    }

    fn step_tab(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.tabs.len() as isize;
        if count > 0 {
            let ix = (self.active as isize + step).rem_euclid(count);
            self.activate(ix as usize, window, cx);
        }
    }

    fn close_tab(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.iter().find(|tab| tab.id == id) else {
            return;
        };
        let busy = matches!(&tab.view, TabView::Query(query) if query.read(cx).is_busy());
        if !busy {
            self.remove_tab(id, window, cx);
            return;
        }
        let title = tr!("workspace.close_title", name = tab.title);
        let this = cx.entity().downgrade();
        confirm_busy(title, window, cx, move |window, cx| {
            _ = this.update(cx, |this, cx| this.remove_tab(id, window, cx));
        });
    }

    fn remove_tab(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.tabs.iter().position(|tab| tab.id == id) else {
            return;
        };
        if let TabView::Query(query) = &self.tabs[ix].view {
            let text = query.read(cx).text(cx);
            Settings::update(cx, |settings| settings.remember_query(&text));
        }
        self.tabs.remove(ix);
        let was_active = self.active == ix;
        if self.active > ix || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        if was_active {
            self.tab_scroll.scroll_to_item(self.active);
        }
        self.focus_active(window, cx);
        cx.notify();
    }

    fn has_busy_query(&self, cx: &App) -> bool {
        self.tabs
            .iter()
            .any(|tab| matches!(&tab.view, TabView::Query(query) if query.read(cx).is_busy()))
    }

    /// Query text goes into the history before its tab disappears.
    fn remember_drafts(&self, cx: &mut App) {
        let drafts: Vec<_> = self
            .tabs
            .iter()
            .filter_map(|tab| match &tab.view {
                TabView::Query(query) => Some(query.read(cx).text(cx)),
                _ => None,
            })
            .collect();
        if !drafts.is_empty() {
            Settings::update(cx, |settings| {
                for draft in &drafts {
                    settings.remember_query(draft);
                }
            });
        }
    }

    fn should_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.remember_drafts(cx);
        if !self.has_busy_query(cx) {
            return true;
        }
        confirm_busy(
            tr!("workspace.close_title", name = "Litable"),
            window,
            cx,
            |window, _| {
                window.remove_window();
            },
        );
        false
    }

    // --- Rendering ---

    fn render_title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let name = match &self.database {
            Some(database) => database.name(),
            None => "Litable".into(),
        };
        let current = self
            .database
            .as_ref()
            .and_then(|database| database.path())
            .map(Path::to_path_buf);
        let current_d1 = self
            .database
            .as_ref()
            .and_then(|database| database.remote())
            .map(|remote| remote.address.clone());
        let dark = cx.theme().is_dark();
        let language_target = this.clone();
        let refresh_target = this.clone();
        let auto_refresh = self.auto_refresh;
        TitleBar::new()
            // Windows treats the title bar as a drag area and swallows clicks on it,
            // so every group of buttons has to cover it with `occlude`.
            .child(
                div().occlude().child(
                    Button::new("database-menu")
                        .ghost()
                        .small()
                        .icon(gpui_kit::assets::IconName::Database)
                        .label(name)
                        .dropdown_caret(true)
                        .dropdown_menu(move |menu, _, cx| {
                            let menu = menu
                                .menu(tr!("workspace.open"), Box::new(OpenDatabase))
                                .menu(tr!("workspace.create"), Box::new(NewDatabase))
                                .menu(tr!("d1.connect"), Box::new(ConnectD1));
                            let recent: Vec<_> = cx
                                .global::<Settings>()
                                .recent
                                .iter()
                                .filter(|path| Some(*path) != current.as_ref())
                                .cloned()
                                .collect();
                            let recent_d1: Vec<_> = cx
                                .global::<Settings>()
                                .d1
                                .iter()
                                .filter(|address| Some(*address) != current_d1.as_ref())
                                .cloned()
                                .collect();
                            if recent.is_empty() && recent_d1.is_empty() {
                                return menu;
                            }
                            let menu =
                                recent.into_iter().fold(
                                    menu.separator()
                                        .label(tr!("workspace.recent"))
                                        .max_w(px(480.)),
                                    |menu, path| {
                                        let this = this.clone();
                                        menu.item(
                                            PopupMenuItem::new(format!(
                                                "{}  {}",
                                                file_name(&path),
                                                folder(&path)
                                            ))
                                            .on_click(move |_, window, cx| {
                                                _ = this.update(cx, |this, cx| {
                                                    this.open_path(path.clone(), window, cx);
                                                });
                                            }),
                                        )
                                    },
                                );
                            recent_d1.into_iter().fold(menu, |menu, address| {
                                let this = this.clone();
                                menu.item(
                                    PopupMenuItem::new(format!("{}  Cloudflare D1", address.name))
                                        .on_click(move |_, window, cx| {
                                            _ = this.update(cx, |this, cx| {
                                                this.open_d1(address.clone(), window, cx);
                                            });
                                        }),
                                )
                            })
                        }),
                ),
            )
            .child(
                h_flex()
                    .occlude()
                    .mr_2()
                    .gap_1()
                    .when_some(self.database.as_ref(), |this, database| {
                        let locked = database.read_only();
                        let remote = database.remote().is_some();
                        this.child(
                            Button::new("new-query")
                                .ghost()
                                .small()
                                .icon(IconName::Plus)
                                .label(tr!("workspace.query"))
                                .tooltip_with_action(tr!("workspace.new_query"), &NewQuery, None)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.new_query_here(window, cx);
                                })),
                        )
                        .child(
                            Button::new("auto-refresh")
                                .ghost()
                                .small()
                                .icon(gpui_kit::assets::IconName::Timer)
                                .when_some(auto_refresh, |this, seconds| {
                                    this.label(tr!("unit.seconds", value = seconds))
                                })
                                .selected(auto_refresh.is_some())
                                .tooltip(tr!("refresh.automatically"))
                                .dropdown_menu(move |menu, _, _| {
                                    let menu = menu.label(tr!("refresh.automatically"));
                                    let menu = std::iter::once(None)
                                        .chain(REFRESH_INTERVALS.map(Some))
                                        .fold(menu, |menu, seconds| {
                                            let this = refresh_target.clone();
                                            let label = match seconds {
                                                Some(seconds) => {
                                                    tr!("refresh.every", count = seconds)
                                                }
                                                None => tr!("refresh.off"),
                                            };
                                            menu.item(
                                                PopupMenuItem::new(label)
                                                    .checked(seconds == auto_refresh)
                                                    .on_click(move |_, window, cx| {
                                                        _ = this.update(cx, |this, cx| {
                                                            this.set_auto_refresh(
                                                                seconds, window, cx,
                                                            );
                                                        });
                                                    }),
                                            )
                                        });
                                    match remote {
                                        true => menu.separator().label(tr!("refresh.billed")),
                                        false => menu,
                                    }
                                }),
                        )
                        .child(
                            Button::new("read-only")
                                .ghost()
                                .small()
                                .icon(if locked {
                                    gpui_kit::assets::IconName::Lock
                                } else {
                                    gpui_kit::assets::IconName::LockOpen
                                })
                                .label(if locked {
                                    tr!("workspace.read_only")
                                } else {
                                    tr!("workspace.writable")
                                })
                                .selected(locked)
                                .tooltip(if locked {
                                    tr!("workspace.allow_changes")
                                } else {
                                    tr!("workspace.block_changes")
                                })
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_read_only(window, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("language")
                            .ghost()
                            .small()
                            .icon(gpui_kit::assets::IconName::Languages)
                            .tooltip(tr!("language.choose"))
                            .dropdown_menu(move |menu, _, _| {
                                Language::ALL.into_iter().fold(menu, |menu, language| {
                                    let this = language_target.clone();
                                    menu.item(
                                        PopupMenuItem::new(language.name())
                                            .checked(language == i18n::current())
                                            .on_click(move |_, window, cx| {
                                                _ = this.update(cx, |this, cx| {
                                                    this.set_language(language, window, cx);
                                                });
                                            }),
                                    )
                                })
                            }),
                    )
                    .child(
                        Button::new("theme")
                            .ghost()
                            .small()
                            .icon(if dark { IconName::Sun } else { IconName::Moon })
                            .tooltip(if dark {
                                tr!("workspace.light_theme")
                            } else {
                                tr!("workspace.dark_theme")
                            })
                            .on_click(move |_, window, cx| {
                                set_dark(!dark, Some(window), cx);
                                Settings::update(cx, |settings| settings.dark = Some(!dark));
                            }),
                    ),
            )
    }

    fn render_welcome(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let recent = cx.global::<Settings>().recent.clone();
        let recent_d1 = cx.global::<Settings>().d1.clone();
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .child(
                v_flex()
                    .w(px(440.))
                    .gap_4()
                    .child(
                        div()
                            .text_xl()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(tr!("workspace.welcome")),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(muted)
                            .child(tr!("workspace.welcome_hint")),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("welcome-open")
                                    .primary()
                                    .icon(IconName::FolderOpen)
                                    .label(tr!("workspace.open"))
                                    .loading(self.opening)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.prompt_open(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("welcome-create")
                                    .outline()
                                    .icon(gpui_kit::assets::IconName::DatabasePlus)
                                    .label(tr!("workspace.create"))
                                    .disabled(self.opening)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.prompt_create(window, cx);
                                    })),
                            ),
                    )
                    .child(
                        h_flex().child(
                            Button::new("welcome-d1")
                                .outline()
                                .icon(gpui_kit::assets::IconName::Cloud)
                                .label(tr!("d1.connect"))
                                .disabled(self.opening)
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.prompt_d1(window, cx)),
                                ),
                        ),
                    )
                    .when(!recent.is_empty() || !recent_d1.is_empty(), |this| {
                        this.child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(muted)
                                        .child(tr!("workspace.recent")),
                                )
                                .children(recent.into_iter().map(|path| {
                                    let label = path.display().to_string();
                                    Button::new(SharedString::from(format!("recent-{label}")))
                                        .ghost()
                                        .small()
                                        .w_full()
                                        .justify_start()
                                        .child(
                                            h_flex()
                                                .w_full()
                                                .gap_2()
                                                .child(div().flex_none().child(file_name(&path)))
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .truncate()
                                                        .text_color(muted)
                                                        .child(folder(&path)),
                                                ),
                                        )
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.open_path(path.clone(), window, cx);
                                        }))
                                }))
                                .children(recent_d1.into_iter().map(|address| {
                                    let id = format!("recent-d1-{}", address.name);
                                    Button::new(SharedString::from(id))
                                        .ghost()
                                        .small()
                                        .w_full()
                                        .justify_start()
                                        .child(
                                            h_flex()
                                                .w_full()
                                                .gap_2()
                                                .child(
                                                    div().flex_none().child(address.name.clone()),
                                                )
                                                .child(
                                                    div().text_color(muted).child("Cloudflare D1"),
                                                ),
                                        )
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.open_d1(address.clone(), window, cx);
                                        }))
                                })),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_tabs(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ids: Vec<_> = self.tabs.iter().map(|tab| tab.id).collect();
        // Only the layout tells whether the tabs fit, so the menu that lists
        // them follows one frame later. It takes some room from the tabs.
        let overflows = |scroll: &ScrollHandle| scroll.max_offset().x > px(0.);
        let has_menu = overflows(&self.tab_scroll);
        cx.on_next_frame(window, move |this, _, cx| {
            if overflows(&this.tab_scroll) != has_menu {
                this.tab_scroll.scroll_to_item(this.active);
                cx.notify();
            }
        });
        TabBar::new("workspace-tabs")
            .small()
            .track_scroll(&self.tab_scroll)
            .menu(has_menu)
            .children(self.tabs.iter().map(|tab| {
                let id = tab.id;
                Tab::new()
                    .label(tab.title.clone())
                    .prefix(Icon::new(tab.icon).small().ml_2())
                    .suffix(
                        Button::new(("close-tab", id))
                            .ghost()
                            .xsmall()
                            .mr_1()
                            .icon(IconName::Close)
                            .tooltip(tr!("workspace.close_tab"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.close_tab(id, window, cx);
                            })),
                    )
            }))
            .selected_index(self.active)
            .on_click(cx.listener(move |this, ix: &usize, window, cx| {
                let position = ids
                    .get(*ix)
                    .and_then(|id| this.tabs.iter().position(|tab| tab.id == *id));
                // The tab bar itself scrolls to a clicked tab.
                if let Some(ix) = position {
                    this.select_tab(ix, window, cx);
                }
            }))
    }

    fn render_active(&self, cx: &mut Context<Self>) -> AnyElement {
        match self.tabs.get(self.active).map(|tab| &tab.view) {
            Some(TabView::Table(table)) => table.clone().into_any_element(),
            Some(TabView::Query(query)) => query.clone().into_any_element(),
            Some(TabView::Definition(editor)) => Editor::new(editor)
                .readonly(true)
                .bordered(false)
                .h(gpui_kit::relative(1.))
                .aria_label(tr!("common.object_sql"))
                .into_any_element(),
            None => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(tr!("workspace.pick_table"))
                .child(
                    Button::new("empty-new-query")
                        .outline()
                        .small()
                        .icon(IconName::Plus)
                        .label(tr!("workspace.new_query"))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.new_query_here(window, cx)),
                        ),
                )
                .into_any_element(),
        }
    }

    fn render_database(
        &self,
        database: &Database,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let schema = self.schema.borrow();
        let count = |kind| schema.of_kind(kind).count() as u64;
        let counts = format!(
            "{}, {}",
            tr_count!("workspace.tables", count(ObjectKind::Table)),
            tr_count!("workspace.views", count(ObjectKind::View)),
        );
        drop(schema);
        v_flex()
            .size_full()
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable("sidebar-and-content")
                        .child(
                            resizable_panel()
                                .size(px(240.))
                                .size_range(px(160.)..px(500.))
                                .child(
                                    div().size_full().bg(cx.theme().sidebar).child(
                                        List::new(&self.sidebar)
                                            .search_placeholder(tr!("sidebar.search")),
                                    ),
                                ),
                        )
                        .child(
                            resizable_panel().child(
                                v_flex()
                                    .size_full()
                                    .when(!self.tabs.is_empty(), |this| {
                                        this.child(self.render_tabs(window, cx))
                                    })
                                    .child(div().flex_1().min_h_0().child(self.render_active(cx))),
                            ),
                        ),
                ),
            )
            .child(
                StatusBar::new()
                    .left(div().truncate().child(database.location()))
                    .right(counts)
                    .when_some(self.file_size, |this, size| {
                        this.right(format_bytes(size))
                            .right(format!("SQLite {}", rusqlite::version()))
                    }),
            )
            .into_any_element()
    }
}

fn confirm_busy(
    title: String,
    window: &mut Window,
    cx: &mut App,
    proceed: impl Fn(&mut Window, &mut App) + 'static,
) {
    let proceed = std::rc::Rc::new(proceed);
    window.open_alert_dialog(cx, move |alert, _, _| {
        let proceed = proceed.clone();
        alert
            .title(title.clone())
            .description(tr!("workspace.close_busy"))
            .confirm()
            .cancel_text(tr!("common.cancel"))
            .ok_text(tr!("common.close"))
            .ok_variant(ButtonVariant::Danger)
            .on_ok(move |_, window, cx| {
                proceed(window, cx);
                true
            })
    });
}

pub fn set_dark(dark: bool, window: Option<&mut Window>, cx: &mut App) {
    let mode = if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    Theme::change(mode, window, cx);
    // The default dark theme makes column headers almost unreadable.
    let theme = Theme::global_mut(cx);
    theme.table_head_foreground = theme.muted_foreground;
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match self.database.clone() {
            Some(database) => self.render_database(&database, window, cx),
            None => self.render_welcome(cx),
        };
        v_flex()
            .id("workspace")
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .track_focus(&self.focus_handle)
            .on_action(
                cx.listener(|this, _: &OpenDatabase, window, cx| this.prompt_open(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &NewDatabase, window, cx| this.prompt_create(window, cx)),
            )
            .on_action(cx.listener(|this, _: &ConnectD1, window, cx| this.prompt_d1(window, cx)))
            .on_action(
                cx.listener(|this, _: &NewQuery, window, cx| this.new_query_here(window, cx)),
            )
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                if let Some(id) = this.tabs.get(this.active).map(|tab| tab.id) {
                    this.close_tab(id, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| this.step_tab(1, window, cx)))
            .on_action(
                cx.listener(|this, _: &PreviousTab, window, cx| this.step_tab(-1, window, cx)),
            )
            .on_action(cx.listener(|this, _: &Refresh, window, cx| this.refresh(window, cx)))
            .drag_over::<ExternalPaths>(|style, _, _, cx| style.bg(cx.theme().drop_target))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                if let Some(path) = paths.paths().first() {
                    this.open_path(path.clone(), window, cx);
                }
            }))
            .child(self.render_title_bar(cx))
            .child(div().flex_1().min_h_0().child(content))
    }
}

#[cfg(test)]
impl Workspace {
    pub fn database(&self) -> Option<&Database> {
        self.database.as_ref()
    }

    pub fn selected_object(&self, cx: &App) -> Option<String> {
        let sidebar = self.sidebar.read(cx);
        let object = sidebar.delegate().object(sidebar.selected_index()?)?;
        Some(object.name.clone())
    }

    pub fn auto_refresh(&self) -> Option<u64> {
        self.auto_refresh
    }

    pub fn is_opening(&self) -> bool {
        self.opening
    }

    pub fn tab_titles(&self) -> Vec<String> {
        self.tabs.iter().map(|tab| tab.title.to_string()).collect()
    }

    pub fn active_title(&self) -> String {
        self.tabs[self.active].title.to_string()
    }

    /// The titles of the tabs that are not cut off by the tab bar.
    pub fn visible_tab_titles(&self) -> Vec<String> {
        let bar = self.tab_scroll.bounds();
        let scrolled = self.tab_scroll.offset().x;
        let visible = |ix: usize| {
            self.tab_scroll.bounds_for_item(ix).is_some_and(|tab| {
                tab.left() + scrolled >= bar.left() - px(1.)
                    && tab.right() + scrolled <= bar.right() + px(1.)
            })
        };
        let titles = self.tab_titles().into_iter().enumerate();
        titles
            .filter_map(|(ix, title)| visible(ix).then_some(title))
            .collect()
    }

    pub fn active_table(&self) -> Option<Entity<TableTab>> {
        match &self.tabs.get(self.active)?.view {
            TabView::Table(table) => Some(table.clone()),
            _ => None,
        }
    }

    pub fn active_query(&self) -> Option<Entity<QueryTab>> {
        match &self.tabs.get(self.active)?.view {
            TabView::Query(query) => Some(query.clone()),
            _ => None,
        }
    }
}
