//! Tests that operate the real workspace through clicks and keystrokes.

use std::time::Duration;

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Bounds, Entity, TestAppContext, Window, WindowBounds,
    WindowOptions,
    component::{
        ActiveTheme as _, WindowExt as _,
        table::{ColumnSort, TableDelegate as _, TableSelection},
    },
    px, size,
    test::{TestAppContextExt as _, TestWindowExt as _},
};

use super::workspace::Workspace;
use crate::{
    db::{
        d1::testing::{ACCOUNT, FakeCloudflare, TOKEN},
        export::Format,
        testing::TempDatabase,
        value::Cell,
    },
    i18n::Language,
    settings::Settings,
};

const DATA: &str = "
    CREATE TABLE products(id INTEGER PRIMARY KEY, name TEXT NOT NULL, price INTEGER);
    INSERT INTO products(name, price) VALUES ('Coffee', 15000), ('Tea', 8000), ('Milk', 12000);
    CREATE TABLE empty(x);
    CREATE VIEW expensive AS SELECT * FROM products WHERE price > 10000;
    CREATE INDEX products_name ON products(name);";

const TIMEOUT: Duration = Duration::from_secs(20);

struct Harness {
    window: AnyWindowHandle,
    workspace: Entity<Workspace>,
    temp: TempDatabase,
}

impl Harness {
    async fn new(cx: &mut TestAppContext) -> Self {
        // Database work uses real threads and files.
        cx.executor().allow_parking();
        let temp = TempDatabase::new(DATA);
        let path = temp.path();
        cx.update(|cx| {
            gpui_kit::init(cx);
            super::bind_keys(cx);
            cx.set_global(Settings::default());
        });
        let (window, workspace) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                            Default::default(),
                            size(px(1200.), px(800.)),
                        ))),
                        ..Default::default()
                    },
                    cx,
                    |window, cx| cx.new(|cx| Workspace::new(window, cx)),
                )
            })
            .await
            .expect("opening the test window");
        let harness = Self {
            window,
            workspace,
            temp,
        };
        harness.update(cx, |workspace, window, cx| {
            workspace.open_path(path, window, cx);
        });
        harness
            .wait(cx, |workspace, _| workspace.database().is_some())
            .await;
        harness
    }

    fn update<R>(
        &self,
        cx: &mut TestAppContext,
        change: impl FnOnce(&mut Workspace, &mut Window, &mut gpui_kit::Context<Workspace>) -> R,
    ) -> R {
        let workspace = self.workspace.clone();
        let result = cx
            .update_window(self.window, |_, window, cx| {
                workspace.update(cx, |workspace, cx| change(workspace, window, cx))
            })
            .unwrap();
        cx.run_until_parked();
        result
    }

    /// Interacts with the window the way a user would.
    fn act(&self, cx: &mut TestAppContext, action: impl FnOnce(&mut Window, &mut App)) {
        cx.update_window(self.window, |_, window, cx| {
            window.render_frame(cx);
            action(window, cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    async fn wait(
        &self,
        cx: &mut TestAppContext,
        ready: impl Fn(&Workspace, &App) -> bool + 'static,
    ) {
        let workspace = self.workspace.clone();
        cx.wait_for(self.window, TIMEOUT, move |_, cx| {
            ready(workspace.read(cx), cx)
        })
        .await;
    }

    async fn open_table(&self, cx: &mut TestAppContext, name: &'static str) {
        self.act(cx, |window, cx| {
            window.click(gpui_kit::SharedString::from(format!("object-{name}")), cx);
        });
        self.wait(cx, move |workspace, cx| {
            workspace.active_table().is_some_and(|table| {
                let table = table.read(cx);
                table.name() == name && table.total().is_some()
            })
        })
        .await;
    }

    fn select_cell(&self, cx: &mut TestAppContext, row: usize, column: usize) {
        self.update(cx, |workspace, window, cx| {
            let tab = workspace.active_table().unwrap();
            let table = tab.read(cx).table().clone();
            table.update(cx, |table, cx| table.set_selected_cell(row, column, cx));
            tab.update(cx, |tab, cx| tab.focus_table(window, cx));
        });
    }

    fn cells(&self, cx: &mut TestAppContext, column: usize) -> Vec<String> {
        self.update(cx, |workspace, _, cx| {
            let table = workspace.active_table().unwrap();
            let table = table.read(cx).table().read(cx);
            table
                .delegate()
                .rows()
                .iter()
                .map(|row| row[column].full())
                .collect()
        })
    }

    async fn run_query(&self, cx: &mut TestAppContext, sql: &'static str, keys: &'static str) {
        self.update(cx, |workspace, window, cx| {
            let query = workspace.active_query().unwrap();
            let editor = query.read(cx).editor().clone();
            editor.update(cx, |editor, cx| {
                editor.set_value(sql, window, cx);
                editor.focus(window, cx);
            });
        });
        self.act(cx, |window, cx| window.press(keys, cx));
        self.wait(cx, |workspace, cx| {
            !workspace.active_query().unwrap().read(cx).is_running()
        })
        .await;
    }

    async fn wait_for_first_cell(&self, cx: &mut TestAppContext, value: i64) {
        self.wait(cx, move |workspace, cx| {
            let table = workspace.active_table().unwrap();
            let grid = table.read(cx).table().read(cx).delegate();
            grid.cell(0, 0) == Some(&Cell::Integer(value))
        })
        .await;
    }

    /// Answers the save dialog, then returns what was written.
    async fn finish_export(&self, cx: &mut TestAppContext, name: &str) -> String {
        let path = self.temp.file(name);
        cx.simulate_new_path_selection({
            let path = path.clone();
            move |_| Some(path)
        });
        self.wait(cx, {
            let path = path.clone();
            move |_, _| path.exists()
        })
        .await;
        std::fs::read_to_string(path).unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.temp
            .connection()
            .query_row(sql, [], |row| row.get(0))
            .unwrap()
    }
}

#[gpui_kit::test]
async fn browses_and_filters_a_table(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    harness.open_table(cx, "products").await;
    assert_eq!(harness.cells(cx, 1), ["Coffee", "Tea", "Milk"]);

    // The second click goes back to the same tab.
    harness.open_table(cx, "expensive").await;
    harness.open_table(cx, "products").await;
    let titles = harness.update(cx, |workspace, _, _| workspace.tab_titles());
    assert_eq!(titles, ["products", "expensive"]);

    harness.act(cx, |window, cx| {
        window.click("filter", cx);
        window.input("price > 10000", cx);
        window.press("enter", cx);
    });
    harness
        .wait(cx, |workspace, cx| {
            workspace.active_table().unwrap().read(cx).total() == Some(2)
        })
        .await;
    assert_eq!(harness.cells(cx, 1), ["Coffee", "Milk"]);

    harness.act(cx, |window, cx| {
        window.input(" wrong", cx);
        window.press("enter", cx);
    });
    harness
        .wait(cx, |workspace, cx| {
            workspace.active_table().unwrap().read(cx).error().is_some()
        })
        .await;
}

#[gpui_kit::test]
async fn edits_a_cell_after_showing_the_sql(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    harness.open_table(cx, "products").await;
    harness.select_cell(cx, 1, 2);
    harness.act(cx, |window, cx| window.press("enter", cx));
    harness.act(cx, |window, cx| {
        window.press("secondary-a", cx);
        window.input("9500", cx);
    });
    assert_eq!(
        harness.count("SELECT price FROM products WHERE id = 2"),
        8000
    );

    harness.act(cx, |window, cx| window.click("save-edit", cx));
    harness
        .wait(cx, |workspace, cx| {
            let table = workspace.active_table().unwrap();
            let table = table.read(cx).table().read(cx);
            table.delegate().cell(1, 2) == Some(&Cell::Integer(9500))
        })
        .await;
    assert_eq!(
        harness.count("SELECT price FROM products WHERE id = 2"),
        9500
    );
}

#[gpui_kit::test]
async fn edits_a_cell_with_the_keyboard_only(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    harness.open_table(cx, "products").await;
    harness.update(cx, |workspace, window, cx| {
        let tab = workspace.active_table().unwrap();
        tab.update(cx, |tab, cx| tab.focus_table(window, cx));
    });
    // First row, then its first cell, then the name column.
    for keys in ["home", "enter", "right", "enter"] {
        harness.act(cx, |window, cx| window.press(keys, cx));
    }
    harness.act(cx, |window, cx| {
        window.press("secondary-a", cx);
        window.input("Coffee", cx);
        window.press("enter", cx);
        window.input("Milk", cx);
        window.press("secondary-enter", cx);
    });
    harness
        .wait(cx, |workspace, cx| {
            let table = workspace.active_table().unwrap();
            let table = table.read(cx).table().read(cx);
            table.delegate().cell(0, 1) == Some(&Cell::Text("Coffee\nMilk".into()))
        })
        .await;
    let name = "SELECT count(*) FROM products WHERE name = 'Coffee' || char(10) || 'Milk'";
    assert_eq!(harness.count(name), 1);

    // The same cell stays selected, so the next column is one key away.
    harness.act(cx, |window, cx| window.press("right", cx));
    let selection = harness.update(cx, |workspace, _, cx| {
        let table = workspace.active_table().unwrap();
        table.read(cx).table().read(cx).selection()
    });
    assert_eq!(selection, TableSelection::Cell(0, 2));

    // Typing replaces the sample query in a new tab.
    harness.act(cx, |window, cx| window.press("secondary-t", cx));
    harness.act(cx, |window, cx| window.input("SELECT 1", cx));
    let text = harness.update(cx, |workspace, _, cx| {
        let query = workspace.active_query().unwrap();
        query.read(cx).editor().read(cx).value()
    });
    assert_eq!(text, "SELECT 1");
}

#[gpui_kit::test]
async fn inserts_and_deletes_rows(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    harness.open_table(cx, "products").await;
    harness.act(cx, |window, cx| window.click("insert-row", cx));
    harness.act(cx, |window, cx| {
        window.click("insert-name", cx);
        window.input("Juice", cx);
    });
    harness.act(cx, |window, cx| window.click("save-insert", cx));
    harness
        .wait(cx, |workspace, cx| {
            workspace.active_table().unwrap().read(cx).total() == Some(4)
        })
        .await;
    assert_eq!(harness.cells(cx, 1), ["Coffee", "Tea", "Milk", "Juice"]);

    harness.select_cell(cx, 0, 0);
    harness.act(cx, |window, cx| window.press("delete", cx));
    assert_eq!(harness.count("SELECT count(*) FROM products"), 4);
    harness.act(cx, |window, cx| window.click("ok", cx));
    harness
        .wait(cx, |workspace, cx| {
            workspace.active_table().unwrap().read(cx).total() == Some(3)
        })
        .await;
    assert_eq!(harness.cells(cx, 1), ["Tea", "Milk", "Juice"]);
}

#[gpui_kit::test]
async fn read_only_mode_blocks_every_change(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    harness.open_table(cx, "products").await;
    harness.act(cx, |window, cx| window.click("read-only", cx));
    harness
        .wait(cx, |workspace, cx| {
            workspace.database().unwrap().read_only()
                && workspace.active_table().unwrap().read(cx).total().is_some()
        })
        .await;
    harness.select_cell(cx, 0, 0);
    harness.act(cx, |window, cx| window.press("delete", cx));
    harness.act(cx, |window, cx| window.press("enter", cx));

    harness.act(cx, |window, cx| window.press("secondary-t", cx));
    harness
        .run_query(cx, "DELETE FROM products", "secondary-enter")
        .await;
    let error = harness.update(cx, |workspace, _, cx| {
        workspace.active_query().unwrap().read(cx).error().cloned()
    });
    assert_eq!(
        error.as_deref(),
        Some("attempt to write a readonly database")
    );
    assert_eq!(harness.count("SELECT count(*) FROM products"), 3);
}

#[gpui_kit::test]
async fn runs_queries_and_refreshes_other_tabs(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    harness.open_table(cx, "products").await;
    harness.act(cx, |window, cx| window.press("secondary-t", cx));

    // The cursor is at the start, so only the first statement runs.
    harness
        .run_query(
            cx,
            "SELECT name FROM products ORDER BY name; DELETE FROM products WHERE id = 1;",
            "secondary-enter",
        )
        .await;
    let first = harness.update(cx, |workspace, _, cx| {
        let query = workspace.active_query().unwrap();
        let table = query.read(cx).result_table().unwrap().read(cx);
        table.delegate().cell(0, 0).cloned()
    });
    assert_eq!(first, Some(Cell::Text("Coffee".into())));
    assert_eq!(harness.count("SELECT count(*) FROM products"), 3);

    harness
        .run_query(
            cx,
            "DELETE FROM products WHERE id = 1; CREATE TABLE added(y);",
            "secondary-shift-enter",
        )
        .await;
    assert_eq!(harness.count("SELECT count(*) FROM products"), 2);
    // The new table shows up in the sidebar, and the open tab is refreshed.
    harness.open_table(cx, "added").await;
    harness.open_table(cx, "products").await;
    harness
        .wait(cx, |workspace, cx| {
            workspace.active_table().unwrap().read(cx).total() == Some(2)
        })
        .await;
}

#[gpui_kit::test]
async fn asks_before_destructive_queries_and_open_transactions(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    harness.act(cx, |window, cx| window.press("secondary-t", cx));

    harness
        .run_query(cx, "DELETE FROM products", "secondary-enter")
        .await;
    assert_eq!(harness.count("SELECT count(*) FROM products"), 3);
    harness.act(cx, |window, cx| window.press("escape", cx));

    harness
        .run_query(
            cx,
            "BEGIN; DELETE FROM products WHERE id = 1;",
            "secondary-shift-enter",
        )
        .await;
    harness.act(cx, |window, cx| window.press("secondary-w", cx));
    let titles = harness.update(cx, |workspace, _, _| workspace.tab_titles());
    assert_eq!(
        titles.len(),
        1,
        "a tab with an open transaction must ask before closing"
    );
    harness.act(cx, |window, cx| window.click("ok", cx));
    let titles = harness.update(cx, |workspace, _, _| workspace.tab_titles());
    assert!(titles.is_empty());
    assert_eq!(harness.count("SELECT count(*) FROM products"), 3);
}

#[gpui_kit::test]
async fn enter_submits_the_insert_form_and_keeps_errors_visible(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    harness.open_table(cx, "products").await;
    harness.act(cx, |window, cx| window.click("insert-row", cx));
    // The name column is required, so the dialog has to stay open.
    harness.act(cx, |window, cx| {
        window.click("insert-price", cx);
        window.input("500", cx);
        window.press("enter", cx);
    });
    harness.act(cx, |window, cx| {
        assert!(window.try_find("insert-name").is_some());
        window.click("insert-name", cx);
        window.input("Water", cx);
        window.press("enter", cx);
    });
    harness
        .wait(cx, |workspace, cx| {
            workspace.active_table().unwrap().read(cx).total() == Some(4)
        })
        .await;
    assert_eq!(
        harness.count("SELECT price FROM products WHERE name = 'Water'"),
        500
    );
}

#[gpui_kit::test]
async fn searches_and_moves_between_pages(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    harness
        .temp
        .connection()
        .execute_batch(
            "INSERT INTO empty WITH RECURSIVE n(i) AS
             (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1200) SELECT i FROM n",
        )
        .unwrap();
    harness.open_table(cx, "empty").await;
    assert_eq!(harness.cells(cx, 0).len(), 500);

    harness.act(cx, |window, cx| window.click("next-page", cx));
    harness.wait_for_first_cell(cx, 501).await;
    harness.act(cx, |window, cx| window.click("previous-page", cx));
    harness.wait_for_first_cell(cx, 1).await;

    harness.act(cx, |window, cx| {
        window.click("search", cx);
        window.input("1200", cx);
        window.press("enter", cx);
    });
    harness.wait_for_first_cell(cx, 1200).await;
    assert_eq!(harness.cells(cx, 0), ["1200"]);
}

#[gpui_kit::test]
async fn exports_a_table_and_a_query_result(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    harness.open_table(cx, "products").await;
    harness.update(cx, |workspace, window, cx| {
        workspace
            .active_table()
            .unwrap()
            .update(cx, |table, cx| table.export(Format::Csv, window, cx));
    });
    let csv = harness.finish_export(cx, "table.csv").await;
    assert_eq!(
        csv,
        "id,name,price\n1,Coffee,15000\n2,Tea,8000\n3,Milk,12000\n"
    );

    harness.act(cx, |window, cx| window.press("secondary-t", cx));
    harness
        .run_query(cx, "SELECT name FROM expensive", "secondary-enter")
        .await;
    harness.update(cx, |workspace, window, cx| {
        workspace
            .active_query()
            .unwrap()
            .update(cx, |query, cx| query.export(Format::Json, window, cx));
    });
    let json = harness.finish_export(cx, "query.json").await;
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(
        json,
        serde_json::json!([{"name": "Coffee"}, {"name": "Milk"}])
    );
}

#[gpui_kit::test]
async fn changes_the_language_of_open_tabs(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    harness.open_table(cx, "products").await;
    let header = |harness: &Harness, cx: &mut TestAppContext| {
        harness.update(cx, |workspace, _, cx| {
            let table = workspace.active_table().unwrap();
            let structure = table.read(cx).structure().read(cx);
            structure.delegate().columns()[0].clone()
        })
    };
    assert_eq!(header(&harness, cx), "Column");

    for (language, expected) in [
        (Language::Indonesian, "Kolom"),
        (Language::Spanish, "Columna"),
        (Language::French, "Colonne"),
        (Language::BrazilianPortuguese, "Coluna"),
        (Language::SimplifiedChinese, "列"),
        (Language::Japanese, "列"),
        (Language::English, "Column"),
    ] {
        harness.update(cx, |workspace, window, cx| {
            workspace.set_language(language, window, cx);
        });
        assert_eq!(header(&harness, cx), expected);
        assert_eq!(cx.read(|cx| cx.global::<Settings>().language), language);
        // Draws every open view in the new language.
        harness.act(cx, |_, _| {});
    }
}

#[gpui_kit::test]
async fn a_file_that_is_not_a_database_keeps_the_open_one(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    let path = harness.temp.file("notes.txt");
    std::fs::write(&path, "only ordinary text, long enough to have a header").unwrap();
    harness.update(cx, |workspace, window, cx| {
        workspace.open_path(path, window, cx);
    });
    harness
        .wait(cx, |workspace, _| !workspace.is_opening())
        .await;
    let open = harness.update(cx, |workspace, _, _| {
        workspace.database().unwrap().path().unwrap().to_path_buf()
    });
    assert_eq!(open, harness.temp.path());
}

#[gpui_kit::test]
async fn sorts_by_a_column(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    harness.open_table(cx, "products").await;
    for (sort, first) in [
        (ColumnSort::Descending, "Coffee"),
        (ColumnSort::Ascending, "Tea"),
        (ColumnSort::Default, "Coffee"),
    ] {
        harness.update(cx, |workspace, window, cx| {
            let table = workspace.active_table().unwrap();
            let grid = table.read(cx).table().clone();
            grid.update(cx, |grid, cx| {
                grid.delegate_mut().perform_sort(2, sort, window, cx);
            });
        });
        harness
            .wait(cx, move |workspace, cx| {
                let table = workspace.active_table().unwrap();
                let grid = table.read(cx).table().read(cx).delegate();
                grid.cell(0, 1) == Some(&Cell::Text(first.into()))
            })
            .await;
    }
}

#[gpui_kit::test]
async fn copies_cells_and_rows(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    harness.open_table(cx, "products").await;
    harness.select_cell(cx, 1, 1);
    for (keys, expected) in [
        ("secondary-c", "Tea"),
        ("secondary-shift-c", "2\tTea\t8000"),
    ] {
        harness.act(cx, |window, cx| window.press(keys, cx));
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(copied.as_deref(), Some(expected));
    }
    // The row panel shows the same row, with a copy button for each value.
    harness.act(cx, |window, cx| window.press("secondary-i", cx));
    harness.act(cx, |window, _| {
        assert!(window.try_find(("copy-field", 3usize)).is_some());
    });
}

#[gpui_kit::test]
async fn remembers_the_theme_and_recent_databases(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    let dark = cx.read(|cx| cx.theme().is_dark());
    harness.act(cx, |window, cx| window.click("theme", cx));
    cx.read(|cx| {
        assert_eq!(cx.theme().is_dark(), !dark);
        let settings = cx.global::<Settings>();
        assert_eq!(settings.dark, Some(!dark));
        assert_eq!(settings.recent, [harness.temp.path()]);
    });
}

const D1_DATA: &str = "
    CREATE TABLE products(id INTEGER PRIMARY KEY, name TEXT, price REAL, photo BLOB);
    INSERT INTO products VALUES
        (1, 'Coffee', 3.0, X'00FF'), (9007199254740993, 'Tea', 1.5, NULL);
    CREATE TABLE numbers(n INTEGER);
    WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 700)
    INSERT INTO numbers SELECT i FROM n;
    CREATE TABLE _cf_KV(key TEXT);";

/// Fills in the connection dialog and opens the database named "shop".
async fn open_d1(harness: &Harness, cx: &mut TestAppContext) {
    harness.act(cx, |window, cx| {
        window.dispatch_action(Box::new(super::ConnectD1), cx);
    });
    harness.act(cx, |window, cx| {
        window.click("d1-account", cx);
        window.input(ACCOUNT, cx);
        window.click("d1-token", cx);
        window.input(TOKEN, cx);
        window.click("connect-d1", cx);
    });
    harness.act(cx, |window, cx| window.click("d1-shop", cx));
    harness
        .wait(cx, |workspace, _| {
            workspace
                .database()
                .is_some_and(|database| database.remote().is_some())
        })
        .await;
}

#[gpui_kit::test]
async fn browses_a_d1_database_with_exact_values(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    let server = FakeCloudflare::start(D1_DATA);
    open_d1(&harness, cx).await;

    harness.open_table(cx, "products").await;
    assert_eq!(harness.cells(cx, 0), ["1", "9007199254740993"]);
    assert_eq!(harness.cells(cx, 2), ["3.0", "1.5"]);
    assert_eq!(harness.cells(cx, 3), ["BLOB (2 B)", "NULL"]);

    // Locked at first, so not even the shortcuts change anything.
    harness.select_cell(cx, 0, 1);
    harness.act(cx, |window, cx| window.press("delete", cx));
    harness.act(cx, |window, cx| {
        assert!(!window.has_active_dialog(cx));
    });
    let received = server.statements.lock().unwrap().clone();
    assert!(!received.is_empty());
    assert!(received.iter().all(|sql| sql.starts_with("SELECT")));
    // Only the address is remembered; the token goes to the password store.
    cx.read(|cx| {
        let settings = cx.global::<Settings>();
        assert_eq!(settings.d1[0].name, "shop");
        assert!(!serde_json::to_string(settings).unwrap().contains(TOKEN));
    });
    let saved = crate::secrets::load(ACCOUNT).unwrap().unwrap();
    assert_eq!(saved.reveal(), TOKEN);
}

#[gpui_kit::test]
async fn counts_a_large_d1_table_only_when_asked(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    let server = FakeCloudflare::start(D1_DATA);
    open_d1(&harness, cx).await;
    harness.act(cx, |window, cx| window.click("object-numbers", cx));
    harness.wait_for_first_cell(cx, 1).await;
    let total = |harness: &Harness, cx: &mut TestAppContext| {
        harness.update(cx, |workspace, _, cx| {
            workspace.active_table().unwrap().read(cx).total()
        })
    };
    let counted = || {
        let statements = server.statements.lock().unwrap();
        statements.iter().any(|sql| sql.contains("count(*) FROM"))
    };
    assert_eq!(total(&harness, cx), None);
    assert!(!counted());

    harness.act(cx, |window, cx| window.click("count-rows", cx));
    harness
        .wait(cx, |workspace, cx| {
            workspace.active_table().unwrap().read(cx).total() == Some(700)
        })
        .await;
    assert!(counted());

    harness.update(cx, |workspace, window, cx| {
        let table = workspace.active_table().unwrap();
        table.update(cx, |table, cx| table.export(Format::Csv, window, cx));
    });
    let csv = harness.finish_export(cx, "numbers.csv").await;
    assert!(csv.starts_with("n\n1\n2\n") && csv.ends_with("\n700\n"));
}

#[gpui_kit::test]
async fn runs_only_reading_queries_on_d1(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    let server = FakeCloudflare::start(D1_DATA);
    open_d1(&harness, cx).await;
    harness.act(cx, |window, cx| window.click("new-query", cx));

    harness
        .run_query(cx, "SELECT name FROM products", "secondary-enter")
        .await;
    let query = |harness: &Harness, cx: &mut TestAppContext| {
        harness.update(cx, |workspace, _, cx| {
            let query = workspace.active_query().unwrap();
            let query = query.read(cx);
            (query.result_table().is_some(), query.error().cloned())
        })
    };
    assert_eq!(query(&harness, cx), (true, None));

    harness
        .run_query(
            cx,
            "WITH x AS (SELECT 1) DELETE FROM products WHERE id = 1",
            "secondary-enter",
        )
        .await;
    let expected = crate::i18n::tr!("d1.locked");
    assert_eq!(query(&harness, cx), (false, Some(expected.into())));
    let received = server.statements.lock().unwrap();
    assert!(!received.iter().any(|sql| sql.contains("DELETE")));
}

#[gpui_kit::test]
async fn edits_a_d1_database_after_unlocking_it(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    let server = FakeCloudflare::start(D1_DATA);
    open_d1(&harness, cx).await;
    harness.open_table(cx, "products").await;
    harness.act(cx, |window, cx| window.click("read-only", cx));

    // The key is too large for JavaScript, and still the right row changes.
    harness.select_cell(cx, 1, 2);
    harness.act(cx, |window, cx| window.press("enter", cx));
    harness.act(cx, |window, cx| {
        window.press("secondary-a", cx);
        window.input("4", cx);
        window.press("secondary-enter", cx);
    });
    assert_eq!(harness.cells(cx, 2), ["3.0", "4.0"]);
    let prices = "SELECT group_concat(price, ' ') FROM products";
    assert_eq!(server.text(prices), "3.0 4.0");

    // The filter runs on a session that can only read.
    harness.act(cx, |window, cx| {
        window.click("filter", cx);
        window.input("1); DELETE FROM products; --", cx);
        window.press("enter", cx);
    });
    harness.update(cx, |workspace, _, cx| {
        let table = workspace.active_table().unwrap();
        assert!(table.read(cx).error().is_some());
    });
    assert_eq!(server.text(prices), "3.0 4.0");

    // A query tab changes data too, and asks before it deletes everything.
    harness.act(cx, |window, cx| window.click("new-query", cx));
    harness
        .run_query(cx, "DELETE FROM products", "secondary-enter")
        .await;
    assert_eq!(server.text(prices), "3.0 4.0");
    harness.act(cx, |window, cx| window.click("ok", cx));
    harness
        .wait(cx, |workspace, cx| {
            !workspace.active_query().unwrap().read(cx).is_running()
        })
        .await;
    assert_eq!(server.text("SELECT count(*) || '' FROM products"), "0");
}

#[gpui_kit::test]
async fn a_rejected_token_is_explained_and_not_saved(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    let _server = FakeCloudflare::start("");
    harness.act(cx, |window, cx| {
        window.dispatch_action(Box::new(super::ConnectD1), cx);
    });
    harness.act(cx, |window, cx| {
        window.click("d1-account", cx);
        window.input(ACCOUNT, cx);
        window.click("d1-token", cx);
        window.input("wrong", cx);
        window.click("connect-d1", cx);
    });
    harness.act(cx, |window, cx| {
        assert!(window.has_active_dialog(cx));
    });
    assert!(crate::secrets::load(ACCOUNT).unwrap().is_none());
}

#[gpui_kit::test]
async fn shows_changes_made_elsewhere_only_with_automatic_refresh(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    let server = FakeCloudflare::start(D1_DATA);
    open_d1(&harness, cx).await;
    harness.open_table(cx, "products").await;
    harness.select_cell(cx, 0, 1);

    // Off at first, because every refresh is billed.
    let received = || server.statements.lock().unwrap().len();
    let before = received();
    server.execute("INSERT INTO products(name) VALUES ('Milk'); CREATE TABLE added(x)");
    cx.executor().advance_clock(Duration::from_secs(120));
    cx.run_until_parked();
    assert_eq!(received(), before);
    assert_eq!(harness.cells(cx, 0).len(), 2);

    harness.update(cx, |workspace, window, cx| {
        workspace.set_auto_refresh(Some(5), window, cx);
    });
    cx.run_until_parked();
    assert_eq!(harness.cells(cx, 0).len(), 3);
    // The new table comes first in the list, and the highlight stays in place.
    harness.update(cx, |workspace, _, cx| {
        assert_eq!(workspace.selected_object(cx).as_deref(), Some("products"));
    });

    harness.select_cell(cx, 0, 1);
    server.execute("UPDATE products SET name = 'Oat milk' WHERE name = 'Milk'");
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    assert_eq!(harness.cells(cx, 1)[2], "Oat milk");
    harness.update(cx, |workspace, _, cx| {
        let table = workspace.active_table().unwrap().read(cx).table().clone();
        assert_eq!(super::grid::selected_row(table.read(cx)), Some(0));
    });

    // While nothing changes, no rows are read, except once a minute.
    let since = received();
    for _ in 0..11 {
        cx.executor().advance_clock(Duration::from_secs(5));
        cx.run_until_parked();
    }
    let idle = server.statements.lock().unwrap()[since..].to_vec();
    assert_eq!(idle, ["SELECT total_changes()"; 11]);
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    let last = server.statements.lock().unwrap()[since + 11..].to_vec();
    assert!(last.iter().any(|sql| sql.contains("FROM \"products\"")));

    // A failure stops it instead of repeating the same message.
    super::super::db::d1::testing::API.set("http://127.0.0.1:1".into());
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    harness.update(cx, |workspace, _, _| {
        assert_eq!(workspace.auto_refresh(), None);
    });
    assert_eq!(harness.cells(cx, 0).len(), 3);
}

#[gpui_kit::test]
async fn automatic_refresh_also_watches_files(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    harness.open_table(cx, "products").await;
    harness.update(cx, |workspace, window, cx| {
        workspace.set_auto_refresh(Some(5), window, cx);
    });
    cx.run_until_parked();
    harness
        .temp
        .connection()
        .execute_batch("DELETE FROM products WHERE name = 'Tea'")
        .unwrap();
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    assert_eq!(harness.cells(cx, 1), ["Coffee", "Milk"]);
}

#[gpui_kit::test]
async fn scrolls_to_the_tab_that_is_shown(cx: &mut TestAppContext) {
    let harness = Harness::new(cx).await;
    let visible = |cx: &mut TestAppContext| {
        // The menu appears one frame after the tabs stop fitting.
        for _ in 0..3 {
            harness.act(cx, |_, _| {});
        }
        harness.update(cx, |workspace, _, _| workspace.visible_tab_titles())
    };
    harness.act(cx, |window, cx| window.click("new-query", cx));
    harness.act(cx, |window, _| assert!(window.try_find("more").is_none()));
    for _ in 0..19 {
        harness.act(cx, |window, cx| window.click("new-query", cx));
    }
    let titles = visible(cx);
    assert_eq!(titles.last().unwrap(), "Query 20");
    assert!(!titles.contains(&"Query 1".into()));

    // From the last tab to the first and back.
    harness.act(cx, |window, cx| window.press("ctrl-tab", cx));
    assert_eq!(visible(cx)[0], "Query 1");
    harness.act(cx, |window, cx| window.press("ctrl-shift-tab", cx));
    assert_eq!(visible(cx).last().unwrap(), "Query 20");

    // Closing the shown tab shows the one before it.
    harness.act(cx, |window, cx| window.press("secondary-w", cx));
    assert_eq!(visible(cx).last().unwrap(), "Query 19");

    // The menu lists every tab.
    harness.act(cx, |window, cx| window.click("more", cx));
    harness.act(cx, |window, cx| {
        window.press("down", cx);
        window.press("enter", cx);
    });
    let active = harness.update(cx, |workspace, _, _| workspace.active_title());
    assert_eq!(active, "Query 1");

    // Closing the other tabs hides the menu again.
    harness.act(cx, |window, cx| window.press("ctrl-tab", cx));
    for _ in 0..17 {
        harness.act(cx, |window, cx| window.press("secondary-w", cx));
    }
    assert_eq!(visible(cx).len(), 2);
    harness.act(cx, |window, _| assert!(window.try_find("more").is_none()));
}
