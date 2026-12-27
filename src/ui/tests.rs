//! Tests that operate the real workspace through clicks and keystrokes.

use cpui::{Key, Shortcut, Ui};
use cpui_test::{Element, Role, Setup};

use super::{query_tab::QueryTab, table_tab::TableTab, workspace::Workspace};
use crate::{
    db::{
        d1::testing::{ACCOUNT, API, FakeCloudflare, TOKEN},
        export::Format,
        testing::TempDatabase,
        value::Cell,
    },
    i18n::{Language, tr},
    settings::Settings,
};

const DATA: &str = "
    CREATE TABLE products(id INTEGER PRIMARY KEY, name TEXT NOT NULL, price INTEGER);
    INSERT INTO products(name, price) VALUES ('Coffee', 15000), ('Tea', 8000), ('Milk', 12000);
    CREATE TABLE empty(x);
    CREATE VIEW expensive AS SELECT * FROM products WHERE price > 10000;
    CREATE INDEX products_name ON products(name);";

/// The test window has no options, so the shortcuts are set in the first frame.
struct TestApp {
    workspace: Workspace,
    has_keys: bool,
}

impl cpui::App for TestApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        if !std::mem::replace(&mut self.has_keys, true) {
            ui.set_keymap(super::keymap());
        }
        self.workspace.ui(ui);
    }
}

struct Harness {
    window: cpui_test::Harness<TestApp>,
    temp: TempDatabase,
}

impl Harness {
    fn new() -> Self {
        let temp = TempDatabase::new(DATA);
        let mut workspace = Workspace::new(Settings::default());
        workspace.open_path(temp.path());
        let app = TestApp {
            workspace,
            has_keys: false,
        };
        let window = cpui_test::Harness::with(Setup::new().size(1200, 800), app);
        let mut harness = Self { window, temp };
        harness.settle();
        assert!(harness.workspace().database().is_some());
        harness
    }

    fn workspace(&mut self) -> &mut Workspace {
        &mut self.window.app.workspace
    }

    fn table(&mut self) -> &mut TableTab {
        self.workspace().active_table().unwrap()
    }

    fn query(&mut self) -> &mut QueryTab {
        self.workspace().active_query().unwrap()
    }

    /// Draws frames until no work is left, and one more to show its result.
    fn settle(&mut self) {
        for _ in 0..50 {
            self.window.frame();
            if !self.workspace().is_working() {
                self.window.frame();
                return;
            }
        }
        panic!("the work never ends");
    }

    fn click(&mut self, role: Role, name: &str) {
        self.window.click(role, name);
        self.settle();
    }

    fn button(&mut self, name: &str) {
        self.click(Role::Button, name);
    }

    fn key(&mut self, key: Key) {
        self.window.key(key);
        self.settle();
    }

    fn press(&mut self, shortcut: &str) -> Option<String> {
        let output = self.window.shortcut(Shortcut::parse(shortcut).unwrap());
        self.settle();
        output.clipboard
    }

    /// Replaces the text of an input.
    fn fill(&mut self, role: Role, name: &str, text: &str) {
        self.window.click(role, name);
        self.window.shortcut(Shortcut::command('a'));
        self.window.type_text(text);
    }

    fn open_table(&mut self, name: &str) {
        self.click(Role::Link, name);
        assert_eq!(self.table().name(), name);
    }

    fn select_cell(&mut self, row: usize, column: usize) {
        let grid = self.table().grid();
        grid.select(row, column);
        grid.focus();
        self.settle();
    }

    fn cells(&mut self, column: usize) -> Vec<String> {
        self.table().grid().column_texts(column)
    }

    fn run_query(&mut self, sql: &str, keys: &str) {
        self.query().set_text(sql);
        self.settle();
        self.press(keys);
    }

    /// Answers the save dialog, then returns what was written.
    fn export(&mut self, format: Format, name: &str) -> String {
        let path = self.temp.file(name);
        self.workspace().export_active(format);
        self.window.frame();
        self.workspace().save_export(path.clone());
        self.settle();
        std::fs::read_to_string(path).unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.temp
            .connection()
            .query_row(sql, [], |row| row.get(0))
            .unwrap()
    }
}

#[test]
fn browses_and_filters_a_table() {
    let mut harness = Harness::new();
    harness.open_table("products");
    assert_eq!(harness.cells(1), ["Coffee", "Tea", "Milk"]);

    // The second click goes back to the same tab.
    harness.open_table("expensive");
    harness.open_table("products");
    let titles = harness.workspace().tab_titles();
    assert_eq!(titles, ["products", "expensive"]);

    harness.fill(
        Role::TextInput,
        "WHERE filter, such as price > 100",
        "price > 10000",
    );
    harness.key(Key::Enter);
    assert_eq!(harness.table().total(), Some(2));
    assert_eq!(harness.cells(1), ["Coffee", "Milk"]);

    harness.window.type_text(" wrong");
    harness.key(Key::Enter);
    assert!(harness.table().error().is_some());

    // Clearing the filter applies at once.
    harness.window.shortcut(Shortcut::command('a'));
    harness.key(Key::Backspace);
    assert_eq!(harness.cells(1), ["Coffee", "Tea", "Milk"]);
}

#[test]
fn edits_a_cell_after_showing_the_sql() {
    let mut harness = Harness::new();
    harness.open_table("products");
    harness.select_cell(1, 2);
    harness.key(Key::Enter);
    harness.fill(Role::MultilineTextInput, "New value", "9500");
    let price = "SELECT price FROM products WHERE id = 2";
    assert_eq!(harness.count(price), 8000);

    let save = format!("Save  {}", super::SECONDARY_ENTER);
    harness.button(&save);
    assert!(!harness.workspace().has_dialog());
    assert_eq!(harness.cells(2)[1], "9500");
    assert_eq!(harness.count(price), 9500);
}

#[test]
fn edits_a_cell_with_the_keyboard_only() {
    let mut harness = Harness::new();
    harness.open_table("products");
    // The table has the keyboard: first row, then the name column.
    for key in [Key::Home, Key::Right, Key::Enter] {
        harness.key(key);
    }
    assert!(harness.workspace().has_dialog());
    harness.window.shortcut(Shortcut::command('a'));
    harness.window.type_text("Coffee");
    harness.window.key(Key::Enter);
    harness.window.type_text("Milk");
    harness.press("mod-enter");
    let name = "SELECT count(*) FROM products WHERE name = 'Coffee' || char(10) || 'Milk'";
    assert_eq!(harness.count(name), 1);

    // The same cell stays selected, so the next column is one key away.
    harness.key(Key::Right);
    assert_eq!(harness.table().grid().selected_cell(), Some((0, 2)));

    // Typing replaces the sample query in a new tab.
    harness.press("mod-t");
    harness.window.type_text("SELECT 1");
    assert_eq!(harness.query().text(), "SELECT 1");
}

#[test]
fn a_click_selects_the_cell_under_the_pointer() {
    let mut harness = Harness::new();
    harness.open_table("products");
    let rows = harness.window.all(Role::Row);
    let milk = rows.iter().max_by(|a, b| a.rect().y.total_cmp(&b.rect().y));
    let milk = milk.unwrap().rect();
    // The first column is at least 72 wide, the second starts right after it.
    harness
        .window
        .click_at((milk.x + 100., milk.y + milk.h / 2.));
    harness.settle();
    assert_eq!(harness.table().grid().selected_cell(), Some((2, 1)));

    // A double click edits that cell.
    assert!(!harness.workspace().has_dialog());
    harness.window.double_click(Role::Label, "Tea");
    harness.settle();
    assert_eq!(harness.table().grid().selected_cell(), Some((1, 1)));
    assert!(harness.workspace().has_dialog());
}

#[test]
fn inserts_and_deletes_rows() {
    let mut harness = Harness::new();
    harness.open_table("products");
    harness.button("Add row");
    harness.fill(Role::TextInput, "name", "Juice");
    harness.button("Add");
    assert_eq!(harness.table().total(), Some(4));
    assert_eq!(harness.cells(1), ["Coffee", "Tea", "Milk", "Juice"]);

    harness.select_cell(0, 0);
    harness.key(Key::Delete);
    assert_eq!(harness.count("SELECT count(*) FROM products"), 4);
    harness.button("Delete");
    assert_eq!(harness.table().total(), Some(3));
    assert_eq!(harness.cells(1), ["Tea", "Milk", "Juice"]);
}

#[test]
fn read_only_mode_blocks_every_change() {
    let mut harness = Harness::new();
    harness.open_table("products");
    harness.button("Editable");
    assert!(harness.workspace().database().unwrap().read_only());
    harness.select_cell(0, 0);
    harness.key(Key::Delete);
    harness.key(Key::Enter);
    assert!(!harness.workspace().has_dialog());

    harness.press("mod-t");
    harness.run_query("DELETE FROM products", "mod-enter");
    assert_eq!(
        harness.query().error(),
        Some("attempt to write a readonly database")
    );
    assert_eq!(harness.count("SELECT count(*) FROM products"), 3);
}

#[test]
fn runs_queries_and_refreshes_other_tabs() {
    let mut harness = Harness::new();
    harness.open_table("products");
    harness.press("mod-t");

    // Only the statement at the cursor runs.
    harness.run_query(
        "DELETE FROM products WHERE id = 1; SELECT name FROM products ORDER BY name;",
        "mod-enter",
    );
    let grid = harness.query().result().unwrap();
    assert_eq!(grid.rows()[0][0], Cell::Text("Coffee".into()));
    assert_eq!(harness.count("SELECT count(*) FROM products"), 3);

    harness.run_query(
        "DELETE FROM products WHERE id = 1; CREATE TABLE added(y);",
        "mod-shift-enter",
    );
    assert_eq!(harness.count("SELECT count(*) FROM products"), 2);
    // The new table shows up in the sidebar, and the open tab is refreshed.
    harness.open_table("added");
    harness.open_table("products");
    assert_eq!(harness.table().total(), Some(2));
}

#[test]
fn asks_before_destructive_queries_and_open_transactions() {
    let mut harness = Harness::new();
    harness.press("mod-t");

    harness.run_query("DELETE FROM products", "mod-enter");
    assert_eq!(harness.count("SELECT count(*) FROM products"), 3);
    assert!(harness.workspace().has_dialog());
    harness.key(Key::Escape);
    assert!(!harness.workspace().has_dialog());

    harness.run_query(
        "BEGIN; DELETE FROM products WHERE id = 1;",
        "mod-shift-enter",
    );
    harness.press("mod-w");
    assert_eq!(
        harness.workspace().tab_titles().len(),
        1,
        "a tab with an open transaction must ask before closing"
    );
    harness.button("Close");
    assert!(harness.workspace().tab_titles().is_empty());
    assert_eq!(harness.count("SELECT count(*) FROM products"), 3);
}

#[test]
fn completes_names_while_typing() {
    let mut harness = Harness::new();
    harness.press("mod-t");
    harness.window.type_text("SELECT * FROM exp");
    // Enter takes the suggestion instead of starting a new line.
    harness.key(Key::Enter);
    assert_eq!(harness.query().text(), "SELECT * FROM expensive");
    harness.window.key(Key::Enter);
    assert_eq!(harness.query().text(), "SELECT * FROM expensive\n");
}

#[test]
fn enter_submits_the_insert_form_and_keeps_errors_visible() {
    let mut harness = Harness::new();
    harness.open_table("products");
    harness.button("Add row");
    // The name column is required, so the dialog has to stay open.
    harness.fill(Role::TextInput, "price", "500");
    harness.key(Key::Enter);
    assert!(harness.workspace().has_dialog());
    harness.fill(Role::TextInput, "name", "Water");
    harness.key(Key::Enter);
    assert!(!harness.workspace().has_dialog());
    assert_eq!(harness.table().total(), Some(4));
    let price = "SELECT price FROM products WHERE name = 'Water'";
    assert_eq!(harness.count(price), 500);
}

#[test]
fn searches_and_moves_between_pages() {
    let mut harness = Harness::new();
    harness
        .temp
        .connection()
        .execute_batch(
            "INSERT INTO empty WITH RECURSIVE n(i) AS
             (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1200) SELECT i FROM n",
        )
        .unwrap();
    harness.open_table("empty");
    assert_eq!(harness.cells(0).len(), 500);

    harness.button("Next page");
    assert_eq!(harness.cells(0)[0], "501");
    harness.button("Previous page");
    assert_eq!(harness.cells(0)[0], "1");

    harness.fill(Role::TextInput, "Search all columns", "1200");
    harness.key(Key::Enter);
    assert_eq!(harness.cells(0), ["1200"]);
}

#[test]
fn exports_a_table_and_a_query_result() {
    let mut harness = Harness::new();
    harness.open_table("products");
    assert_eq!(
        harness.export(Format::Csv, "table.csv"),
        "id,name,price\n1,Coffee,15000\n2,Tea,8000\n3,Milk,12000\n"
    );

    harness.press("mod-t");
    harness.run_query("SELECT name FROM expensive", "mod-enter");
    let json = harness.export(Format::Json, "query.json");
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(
        json,
        serde_json::json!([{"name": "Coffee"}, {"name": "Milk"}])
    );
}

#[test]
fn changes_the_language_of_open_tabs() {
    let mut harness = Harness::new();
    harness.open_table("products");
    assert_eq!(harness.table().structure().columns()[0], "Column");

    for (language, expected) in [
        (Language::Indonesian, "Kolom"),
        (Language::Spanish, "Columna"),
        (Language::French, "Colonne"),
        (Language::BrazilianPortuguese, "Coluna"),
        (Language::SimplifiedChinese, "列"),
        (Language::Japanese, "列"),
        (Language::English, "Column"),
    ] {
        harness.workspace().set_language(language);
        // Draws every open view in the new language.
        harness.settle();
        assert_eq!(harness.table().structure().columns()[0], expected);
        assert_eq!(harness.workspace().settings().language, language);
    }
}

#[test]
fn a_file_that_is_not_a_database_keeps_the_open_one() {
    let mut harness = Harness::new();
    let path = harness.temp.file("notes.txt");
    std::fs::write(&path, "only ordinary text, long enough to have a header").unwrap();
    harness.workspace().open_path(path);
    harness.settle();
    let open = harness.temp.path();
    assert_eq!(
        harness.workspace().database().unwrap().path(),
        Some(open.as_path())
    );
}

#[test]
fn sorts_by_a_column() {
    let mut harness = Harness::new();
    harness.open_table("products");
    for first in ["Tea", "Coffee", "Coffee"] {
        harness.click(Role::ColumnHeader, "price");
        assert_eq!(harness.cells(1)[0], first);
    }
    assert_eq!(harness.cells(1), ["Coffee", "Tea", "Milk"]);
}

#[test]
fn copies_cells_and_rows() {
    let mut harness = Harness::new();
    harness.open_table("products");
    harness.select_cell(1, 1);
    assert_eq!(harness.press("mod-c").as_deref(), Some("Tea"));
    assert_eq!(
        harness.press("mod-shift-c").as_deref(),
        Some("2\tTea\t8000")
    );
    // The row panel shows the same row, with a copy button for each value.
    harness.press("mod-i");
    let buttons = harness.window.all(Role::Button);
    let copy = |button: &&Element| button.name() == Some("Copy value");
    assert_eq!(buttons.iter().filter(copy).count(), 3);
}

#[test]
fn remembers_the_theme_and_recent_databases() {
    let mut harness = Harness::new();
    assert_eq!(harness.workspace().settings().dark, None);
    for (name, dark) in [
        ("Dark", Some(true)),
        ("Light", Some(false)),
        ("System", None),
    ] {
        harness.button("Theme");
        harness.click(Role::MenuItem, name);
        assert_eq!(harness.workspace().settings().dark, dark);
    }
    let path = harness.temp.path();
    assert_eq!(harness.workspace().settings().recent, [path]);
}

#[test]
fn keeps_a_scrolled_table_in_place_behind_other_tabs() {
    let mut harness = Harness::new();
    harness
        .temp
        .connection()
        .execute_batch(
            "INSERT INTO empty WITH RECURSIVE n(i) AS
             (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 400) SELECT i FROM n",
        )
        .unwrap();
    harness.open_table("empty");
    let table = harness.window.only(Role::Table).center();
    harness.window.scroll_at(table, 0., 2000.);
    harness.settle();
    let offset = harness.table().grid().offset();
    assert!(offset > 1000.);
    harness.open_table("products");
    harness.open_table("empty");
    assert!((harness.table().grid().offset() - offset).abs() < 1.);
}

const D1_DATA: &str = "
    CREATE TABLE products(id INTEGER PRIMARY KEY, name TEXT, price REAL, photo BLOB);
    INSERT INTO products VALUES
        (1, 'Coffee', 3.0, X'00FF'), (9007199254740993, 'Tea', 1.5, NULL);
    CREATE TABLE numbers(n INTEGER);
    WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 700)
    INSERT INTO numbers SELECT i FROM n;
    CREATE TABLE _cf_KV(key TEXT);";

/// Fills in the connection dialog.
fn connect_d1(harness: &mut Harness, token: &str) {
    let name = harness.workspace().database().unwrap().name();
    harness.button(&name);
    harness.click(Role::MenuItem, "Connect to Cloudflare D1…");
    harness.fill(Role::TextInput, "Account ID", ACCOUNT);
    harness.fill(Role::PasswordInput, "API token", token);
    harness.button("Show databases");
    // The answer comes from another thread, but the job waits for it.
    harness.settle();
}

/// Opens the database named "shop".
fn open_d1(harness: &mut Harness) {
    connect_d1(harness, TOKEN);
    harness.button("shop");
    assert!(harness.workspace().database().unwrap().remote().is_some());
}

#[test]
fn browses_a_d1_database_with_exact_values() {
    let mut harness = Harness::new();
    let server = FakeCloudflare::start(D1_DATA);
    open_d1(&mut harness);

    harness.open_table("products");
    assert_eq!(harness.cells(0), ["1", "9007199254740993"]);
    assert_eq!(harness.cells(2), ["3.0", "1.5"]);
    assert_eq!(harness.cells(3), ["BLOB (2 B)", "NULL"]);

    // Locked at first, so not even the shortcuts change anything.
    harness.select_cell(0, 1);
    harness.key(Key::Delete);
    assert!(!harness.workspace().has_dialog());
    let received = server.statements.lock().unwrap().clone();
    assert!(!received.is_empty());
    assert!(received.iter().all(|sql| sql.starts_with("SELECT")));
    // Only the address is remembered; the token goes to the password store.
    let settings = harness.workspace().settings();
    assert_eq!(settings.d1[0].name, "shop");
    assert!(!serde_json::to_string(settings).unwrap().contains(TOKEN));
    let saved = crate::secrets::load(ACCOUNT).unwrap().unwrap();
    assert_eq!(saved.reveal(), TOKEN);
}

#[test]
fn counts_a_large_d1_table_only_when_asked() {
    let mut harness = Harness::new();
    let server = FakeCloudflare::start(D1_DATA);
    open_d1(&mut harness);
    harness.open_table("numbers");
    assert_eq!(harness.cells(0)[0], "1");
    let counted = || {
        let statements = server.statements.lock().unwrap();
        statements.iter().any(|sql| sql.contains("count(*) FROM"))
    };
    assert_eq!(harness.table().total(), None);
    assert!(!counted());

    harness.button("Count rows");
    assert_eq!(harness.table().total(), Some(700));
    assert!(counted());

    let csv = harness.export(Format::Csv, "numbers.csv");
    assert!(csv.starts_with("n\n1\n2\n") && csv.ends_with("\n700\n"));
}

#[test]
fn runs_only_reading_queries_on_d1() {
    let mut harness = Harness::new();
    let server = FakeCloudflare::start(D1_DATA);
    open_d1(&mut harness);
    harness.button("Query");

    harness.run_query("SELECT name FROM products", "mod-enter");
    assert!(harness.query().result().is_some());
    assert_eq!(harness.query().error(), None);

    harness.run_query(
        "WITH x AS (SELECT 1) DELETE FROM products WHERE id = 1",
        "mod-enter",
    );
    assert!(harness.query().result().is_none());
    assert_eq!(harness.query().error(), Some(&tr!("d1.locked")[..]));
    let received = server.statements.lock().unwrap();
    assert!(!received.iter().any(|sql| sql.contains("DELETE")));
}

#[test]
fn edits_a_d1_database_after_unlocking_it() {
    let mut harness = Harness::new();
    let server = FakeCloudflare::start(D1_DATA);
    open_d1(&mut harness);
    harness.open_table("products");
    harness.button("Read only");

    // The key is too large for JavaScript, and still the right row changes.
    harness.select_cell(1, 2);
    harness.key(Key::Enter);
    harness.window.shortcut(Shortcut::command('a'));
    harness.window.type_text("4");
    harness.press("mod-enter");
    assert_eq!(harness.cells(2), ["3.0", "4.0"]);
    let prices = "SELECT group_concat(price, ' ') FROM products";
    assert_eq!(server.text(prices), "3.0 4.0");

    // The filter runs on a session that can only read.
    harness.fill(
        Role::TextInput,
        "WHERE filter, such as price > 100",
        "1); DELETE FROM products; --",
    );
    harness.key(Key::Enter);
    assert!(harness.table().error().is_some());
    assert_eq!(server.text(prices), "3.0 4.0");

    // A query tab changes data too, and asks before it deletes everything.
    harness.button("Query");
    harness.run_query("DELETE FROM products", "mod-enter");
    assert_eq!(server.text(prices), "3.0 4.0");
    harness.button("Run");
    assert_eq!(server.text("SELECT count(*) || '' FROM products"), "0");
}

#[test]
fn a_rejected_token_is_explained_and_not_saved() {
    let mut harness = Harness::new();
    let _server = FakeCloudflare::start("");
    connect_d1(&mut harness, "wrong");
    assert!(harness.workspace().has_dialog());
    assert!(!harness.window.all(Role::Alert).is_empty());
    assert!(crate::secrets::load(ACCOUNT).unwrap().is_none());
}

#[test]
fn shows_changes_made_elsewhere_only_with_automatic_refresh() {
    let mut harness = Harness::new();
    let server = FakeCloudflare::start(D1_DATA);
    open_d1(&mut harness);
    harness.open_table("products");
    harness.select_cell(0, 1);

    // Off at first, because every refresh is billed.
    let received = || server.statements.lock().unwrap().len();
    let before = received();
    server.execute("INSERT INTO products(name) VALUES ('Milk'); CREATE TABLE added(x)");
    harness.settle();
    assert_eq!(received(), before);
    assert_eq!(harness.cells(0).len(), 2);

    harness.workspace().set_auto_refresh(Some(5));
    harness.settle();
    assert_eq!(harness.cells(0).len(), 3);
    // The new table comes first in the list, and the highlight stays in place.
    assert_eq!(harness.workspace().selected_object(), Some("products"));

    let next = |harness: &mut Harness| {
        harness.workspace().end_pause();
        harness.settle();
    };
    harness.select_cell(0, 1);
    server.execute("UPDATE products SET name = 'Oat milk' WHERE name = 'Milk'");
    next(&mut harness);
    assert_eq!(harness.cells(1)[2], "Oat milk");
    assert_eq!(harness.table().grid().selected_row(), Some(0));

    // While nothing changes, no rows are read, except once a minute.
    let since = received();
    for _ in 0..11 {
        next(&mut harness);
    }
    let idle = server.statements.lock().unwrap()[since..].to_vec();
    assert_eq!(idle, ["SELECT total_changes()"; 11]);
    next(&mut harness);
    let last = server.statements.lock().unwrap()[since + 11..].to_vec();
    assert!(last.iter().any(|sql| sql.contains("FROM \"products\"")));

    // A failure stops it instead of repeating the same message.
    API.set("http://127.0.0.1:1".into());
    next(&mut harness);
    assert_eq!(harness.workspace().auto_refresh(), None);
    assert_eq!(harness.cells(0).len(), 3);
}

#[test]
fn automatic_refresh_also_watches_files() {
    let mut harness = Harness::new();
    harness.open_table("products");
    harness.workspace().set_auto_refresh(Some(5));
    harness.settle();
    harness
        .temp
        .connection()
        .execute_batch("DELETE FROM products WHERE name = 'Tea'")
        .unwrap();
    harness.workspace().end_pause();
    harness.settle();
    assert_eq!(harness.cells(1), ["Coffee", "Milk"]);
}

#[test]
fn scrolls_to_the_tab_that_is_shown() {
    let mut harness = Harness::new();
    let visible = |harness: &mut Harness| -> Vec<String> {
        harness.window.settle();
        let bar = harness.window.only(Role::TabList).rect();
        let tabs = harness.window.all(Role::Tab);
        let inside = tabs.iter().filter(|tab| {
            let tab = tab.rect();
            tab.x >= bar.x - 1. && tab.x + tab.w <= bar.x + bar.w + 1.
        });
        inside
            .map(|tab| tab.name().unwrap_or_default().to_string())
            .collect()
    };
    for _ in 0..20 {
        harness.button("Query");
    }
    let titles = visible(&mut harness);
    assert_eq!(titles.last().unwrap(), "Query 20");
    assert!(!titles.contains(&"Query 1".into()));

    // From the last tab to the first and back.
    harness.press("ctrl-tab");
    assert_eq!(visible(&mut harness)[0], "Query 1");
    harness.press("ctrl-shift-tab");
    assert_eq!(visible(&mut harness).last().unwrap(), "Query 20");

    // Closing the shown tab shows the one before it.
    harness.press("mod-w");
    assert_eq!(harness.workspace().active_title(), "Query 19");
    assert_eq!(visible(&mut harness).last().unwrap(), "Query 19");

    // The menu lists every tab.
    harness.button("Open tabs");
    harness.click(Role::MenuItem, "Query 1");
    assert_eq!(harness.workspace().active_title(), "Query 1");
}

#[test]
fn a_new_query_takes_the_number_of_a_closed_one() {
    let mut harness = Harness::new();
    let open = |harness: &mut Harness| {
        harness.press("mod-t");
        harness.workspace().active_title().to_owned()
    };
    for title in ["Query 1", "Query 2", "Query 3"] {
        assert_eq!(open(&mut harness), title);
    }
    harness.click(Role::Tab, "Query 2");
    harness.press("mod-w");
    assert_eq!(open(&mut harness), "Query 2");
    assert_eq!(open(&mut harness), "Query 4");
    for _ in 0..4 {
        harness.press("mod-w");
    }
    assert_eq!(open(&mut harness), "Query 1");
}

#[test]
fn closes_the_database_after_its_last_tab() {
    let mut harness = Harness::new();
    harness.open_table("products");
    harness.press("mod-w");
    assert!(harness.workspace().tab_titles().is_empty());
    assert!(harness.workspace().database().is_some());

    harness.press("mod-w");
    assert!(harness.workspace().database().is_none());
    assert_eq!(harness.workspace().selected_object(), None);
    // Nothing keeps the file open.
    std::fs::remove_file(harness.temp.path()).unwrap();
    // On the welcome screen there is nothing left to close.
    harness.press("mod-w");
    harness.press("mod-shift-w");
    assert!(!harness.workspace().has_dialog());
}

#[test]
fn closes_the_database_and_its_tabs_at_once() {
    let mut harness = Harness::new();
    harness.open_table("products");
    harness.press("mod-t");
    harness.run_query(
        "BEGIN; DELETE FROM products WHERE id = 1;",
        "mod-shift-enter",
    );
    harness.press("mod-shift-w");
    assert!(harness.workspace().has_dialog(), "a transaction is open");
    harness.key(Key::Escape);
    assert_eq!(harness.workspace().tab_titles().len(), 2);

    harness.press("mod-shift-w");
    harness.button("Close");
    assert!(harness.workspace().database().is_none());
    assert!(harness.workspace().tab_titles().is_empty());
    assert_eq!(harness.count("SELECT count(*) FROM products"), 3);

    let path = harness.temp.path();
    harness.workspace().open_path(path);
    harness.settle();
    harness.open_table("products");
    assert_eq!(harness.cells(0).len(), 3);
}

#[test]
fn a_dialog_keeps_the_database_open() {
    let mut harness = Harness::new();
    harness.open_table("products");
    harness.select_cell(0, 1);
    harness.key(Key::Enter);
    assert!(harness.workspace().has_dialog());
    harness.press("mod-w");
    harness.press("mod-shift-w");
    assert!(harness.workspace().has_dialog());
    assert_eq!(harness.workspace().tab_titles().len(), 1);
}

#[test]
fn a_long_folder_leaves_room_for_the_name() {
    use super::workspace::{breakable, shorten_start};
    assert_eq!(shorten_start("/home/ana", 9), "/home/ana");
    assert_eq!(shorten_start("/home/ana/données", 8), "…données");
    let path = format!("/home/{}", "é".repeat(40));
    let lines = breakable(path.as_ref());
    assert_eq!(lines.replace('\u{200b}', ""), path);
    let lengths: Vec<_> = lines
        .split('\u{200b}')
        .map(|it| it.chars().count())
        .collect();
    assert_eq!(lengths, [1, 5, 32, 8]);
}

#[test]
fn clears_the_recent_databases() {
    let mut harness = Harness::new();
    let path = harness.temp.path();
    harness.press("mod-w");
    assert_eq!(harness.workspace().settings().recent.len(), 1);
    harness.button("Clear recent");
    assert!(harness.workspace().settings().recent.is_empty());
    assert!(harness.window.all(Role::Button).iter().all(|button| {
        let name = button.name().unwrap_or_default();
        name != "Clear recent"
    }));
    assert!(path.exists());
}

#[test]
fn clears_the_recent_databases_from_the_menu_and_keeps_the_d1_account() {
    let mut harness = Harness::new();
    let _server = FakeCloudflare::start(D1_DATA);
    open_d1(&mut harness);
    harness.button("shop");
    harness.click(Role::MenuItem, "Clear recent");
    let settings = harness.workspace().settings();
    assert!(settings.recent.is_empty() && settings.d1.is_empty());
    assert_eq!(settings.d1_account().unwrap(), ACCOUNT);
    assert!(crate::secrets::load(ACCOUNT).unwrap().is_some());
    assert!(harness.workspace().database().is_some());
}

#[test]
fn deletes_and_copies_several_rows() {
    let mut harness = Harness::new();
    harness.open_table("products");
    harness.click(Role::Label, "Coffee");
    harness.press("shift-down");
    assert_eq!(harness.table().grid().selected_rows(), [0, 1]);
    assert_eq!(
        harness.press("mod-shift-c").as_deref(),
        Some("1\tCoffee\t15000\n2\tTea\t8000")
    );
    harness.key(Key::Delete);
    assert!(harness.workspace().has_dialog());
    harness.button("Delete");
    assert_eq!(harness.cells(1), ["Milk"]);
    assert_eq!(harness.count("SELECT count(*) FROM products"), 1);
}

#[test]
fn a_refresh_keeps_only_rows_that_are_still_there() {
    let mut harness = Harness::new();
    harness.open_table("products");
    harness.select_cell(0, 1);
    harness.press("mod-a");
    assert_eq!(harness.table().grid().selected_rows().len(), 3);
    let sql = "DELETE FROM products WHERE id = 2";
    harness.temp.connection().execute_batch(sql).unwrap();
    harness.key(Key::F5);
    assert!(harness.table().grid().selected_rows().len() <= 1);
}

#[test]
fn follows_a_foreign_key() {
    let mut harness = Harness::new();
    harness
        .temp
        .connection()
        .execute_batch(
            "CREATE TABLE sales(id INTEGER PRIMARY KEY, product REFERENCES products, note);
             INSERT INTO sales(product, note) VALUES (2, 'a'), (3, 'b'), (NULL, 'c');",
        )
        .unwrap();
    harness.key(Key::F5);
    harness.open_table("sales");
    harness.select_cell(0, 1);
    harness.press("mod-g");
    assert_eq!(harness.workspace().active_title(), "products");
    assert_eq!(harness.workspace().selected_object(), Some("products"));
    assert_eq!(harness.cells(1), ["Tea"]);

    // The tab is already open now.
    harness.open_table("sales");
    harness.select_cell(1, 1);
    harness.press("mod-g");
    assert_eq!(harness.cells(1), ["Milk"]);
    // NULL and other columns refer to nothing.
    harness.open_table("sales");
    for (row, column) in [(2, 1), (0, 2)] {
        harness.select_cell(row, column);
        harness.press("mod-g");
        assert_eq!(harness.workspace().active_title(), "sales");
    }
}

#[test]
fn saves_and_removes_favorite_queries() {
    let mut harness = Harness::new();
    harness.press("mod-t");
    harness.query().set_text("SELECT 1");
    harness.settle();
    harness.button("Saved queries");
    harness.click(Role::MenuItem, "Save this query…");
    harness.window.type_text("one");
    harness.key(Key::Enter);
    assert!(!harness.workspace().has_dialog());
    let favorites = |harness: &mut Harness| harness.workspace().settings().favorites.clone();
    assert_eq!(favorites(&mut harness)["one"], "SELECT 1");

    // Choosing it adds it below what is there.
    harness.query().set_text("SELECT 2");
    harness.settle();
    harness.button("Saved queries");
    harness.click(Role::MenuItem, "one");
    assert_eq!(harness.query().text(), "SELECT 2;\n\nSELECT 1");

    harness.button("Saved queries");
    harness.click(Role::MenuItem, "Remove");
    let items = harness.window.all(Role::MenuItem);
    let last = items.iter().rfind(|item| item.name() == Some("one"));
    let area = last.unwrap().rect();
    harness
        .window
        .click_at((area.x + area.w / 2., area.y + area.h / 2.));
    harness.settle();
    assert!(favorites(&mut harness).is_empty());
}

#[test]
fn opens_a_local_d1_database_from_a_project() {
    let mut harness = Harness::new();
    let project = harness.temp.file("project");
    let state = project.join(".wrangler/state/v3/d1/miniflare-D1DatabaseObject");
    std::fs::create_dir_all(&state).unwrap();

    harness.workspace().open_path(project.clone());
    harness.settle();
    let name = harness.workspace().database().unwrap().name();
    assert_eq!(name, "test.db", "nothing was found");

    // The hash of the ID "logs-local".
    let hash = "08b805a94583aa5444e5ebe901e68c5dd4433c5c10b551830616dfda6a691f45";
    let file = state.join(format!("{hash}.sqlite"));
    std::fs::copy(harness.temp.path(), &file).unwrap();
    let config =
        r#"{ "d1_databases": [{ "database_id": "logs-local", "database_name": "logs" }] }"#;
    std::fs::write(project.join("wrangler.json"), config).unwrap();
    harness.workspace().open_path(project.clone());
    harness.settle();
    let database = harness.workspace().database().unwrap();
    assert_eq!(database.name(), "logs");
    assert_eq!(database.path(), Some(file.as_path()));
    assert_eq!(harness.workspace().settings().label(&file).unwrap(), "logs");

    // With a second one, the user has to choose.
    std::fs::copy(&file, state.join("ab.sqlite")).unwrap();
    harness.workspace().open_path(project);
    harness.settle();
    assert!(harness.workspace().has_dialog());
    harness.button("Unnamed (ab…)");
    assert_eq!(harness.workspace().database().unwrap().name(), "ab.sqlite");
}

#[test]
fn creates_a_table_with_the_form() {
    let mut harness = Harness::new();
    harness.button("Add a table");
    harness.click(Role::MenuItem, "New table…");
    // Names are needed.
    harness.button("Create");
    assert!(harness.workspace().has_dialog());
    harness.fill(Role::TextInput, "Table name", "notes");
    harness.button("Another column");
    let columns = harness.window.all(Role::TextInput);
    let columns = columns
        .iter()
        .filter(|input| input.name() == Some("Column name"));
    let places: Vec<_> = columns.map(Element::rect).collect();
    assert_eq!(places.len(), 3);
    for (place, name) in places[1..].iter().zip(["body", "done"]) {
        harness.window.click_at((place.x + 10., place.y + 10.));
        harness.window.type_text(name);
    }
    harness.key(Key::Enter);
    assert!(!harness.workspace().has_dialog());
    assert_eq!(harness.table().name(), "notes");
    let columns = harness.table().structure().column_texts(0);
    assert_eq!(columns, ["id", "body", "done"]);
}

#[test]
fn changes_a_table_in_its_structure() {
    let mut harness = Harness::new();
    harness.open_table("products");
    harness.click(Role::RadioButton, "Structure");
    harness.button("Add column…");
    harness.window.type_text("note");
    harness.key(Key::Enter);
    let columns = |harness: &mut Harness| harness.table().structure().column_texts(0);
    assert_eq!(columns(&mut harness), ["id", "name", "price", "note"]);

    harness.click(Role::Label, "note");
    harness.button("Rename column…");
    harness.fill(Role::TextInput, "New name", "remark");
    harness.key(Key::Enter);
    assert_eq!(columns(&mut harness)[3], "remark");

    harness.click(Role::Label, "remark");
    harness.button("Delete column…");
    harness.button("Delete");
    assert_eq!(columns(&mut harness), ["id", "name", "price"]);

    harness.button("Rename table…");
    harness.fill(Role::TextInput, "New name", "goods");
    harness.key(Key::Enter);
    assert_eq!(harness.workspace().active_title(), "goods");
    assert_eq!(harness.table().name(), "goods");
    assert!(harness.table().error().is_none());
    assert_eq!(harness.count("SELECT count(*) FROM goods"), 3);

    harness.button("Delete table…");
    harness.button("Delete");
    assert!(harness.workspace().tab_titles().is_empty());
    let left = "SELECT count(*) FROM sqlite_schema WHERE name = 'goods'";
    assert_eq!(harness.count(left), 0);

    // Nothing can be changed while the database is locked.
    harness.open_table("empty");
    harness.click(Role::RadioButton, "Structure");
    harness.workspace().toggle_read_only();
    harness.settle();
    let buttons = harness.window.all(Role::Button);
    assert!(!buttons.iter().any(|it| it.name() == Some("Add column…")));
}

#[test]
fn imports_a_csv_file() {
    let mut harness = Harness::new();
    let path = harness.temp.file("products.csv");
    std::fs::write(&path, "Price;name;note\n9000;Juice;new\n;Water;\n").unwrap();
    harness.workspace().import_csv(path.clone());
    harness.settle();
    // The file's own name is taken.
    harness.button("Import 2 rows");
    assert!(!harness.workspace().has_dialog());
    assert_eq!(harness.table().name(), "products_2");
    assert_eq!(harness.cells(0), ["9000", "NULL"]);

    // Into the table that exists, where the columns are found by name.
    harness.workspace().import_csv(path.clone());
    harness.settle();
    harness.click(Role::ComboBox, "Target table");
    harness.click(Role::ListBoxOption, "products");
    harness.button("Import 2 rows");
    assert_eq!(harness.table().name(), "products");
    let price = "SELECT price FROM products WHERE name = 'Juice' AND id = 4";
    assert_eq!(harness.count(price), 9000);

    harness.workspace().toggle_read_only();
    harness.workspace().import_csv(path);
    harness.settle();
    assert!(!harness.workspace().has_dialog());
}

#[test]
fn lists_the_shortcuts() {
    let mut harness = Harness::new();
    harness.key(Key::F1);
    assert!(harness.workspace().has_dialog());
    harness.button("Close");
    assert!(!harness.workspace().has_dialog());
}

#[test]
fn only_looks_for_a_new_version_when_asked() {
    let mut harness = Harness::new();
    assert!(!harness.workspace().settings().check_updates);
    harness.button("Help");
    harness.click(Role::MenuItem, "About Litable");
    let news = "Version 999.0.0 is available on the project page";
    let is_shown = |harness: &mut Harness| {
        let texts = harness.window.all(Role::Label);
        texts.iter().any(|text| text.name() == Some(news))
    };
    assert!(!is_shown(&mut harness));
    harness.button("Check for a new version");
    assert!(is_shown(&mut harness));
    harness.click(Role::CheckBox, "Check when Litable starts");
    assert!(harness.workspace().settings().check_updates);
}

#[test]
fn an_empty_table_says_so_in_the_middle() {
    let mut harness = Harness::new();
    harness.open_table("empty");
    let labels = harness.window.all(Role::Label);
    let label = labels.iter().find(|it| it.name() == Some("No rows yet"));
    let label = label.unwrap().rect();
    // The table is to the right of the sidebar, which is 240 wide.
    let middle = (240. + 1200.) / 2.;
    assert!((label.x + label.w / 2. - middle).abs() < 5., "{label:?}");
}
