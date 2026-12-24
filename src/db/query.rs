//! Loads pages of table rows and runs free-form SQL.

use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use rusqlite::{Connection, params_from_iter, types::Value};

use super::{
    schema::{RowKey, TableInfo},
    value::{Cell, quote_identifier},
};
use crate::i18n::tr;

/// Rows per page in a table tab.
pub const PAGE_SIZE: usize = 500;
/// The most rows kept in memory for one query result.
pub const RESULT_LIMIT: usize = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Ascending,
    Descending,
}

/// The part of a table the user asked for: search, filter and order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Browse {
    /// Text to look for in every column.
    pub search: String,
    /// The WHERE expression written by the user.
    pub filter: String,
    pub sort: Option<(String, Direction)>,
}

impl Browse {
    pub fn is_filtered(&self) -> bool {
        !self.search.trim().is_empty() || !self.filter.trim().is_empty()
    }

    fn conditions(&self, table: &TableInfo) -> (String, Vec<Value>) {
        let mut conditions = Vec::new();
        let mut parameters = Vec::new();
        let filter = self.filter.trim();
        if !filter.is_empty() {
            // The newline keeps a trailing `--` comment from swallowing the parenthesis.
            conditions.push(format!("({filter}\n)"));
        }
        let search = self.search.trim();
        if !search.is_empty() {
            let pattern = search
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_");
            parameters.push(Value::Text(format!("%{pattern}%")));
            let columns: Vec<_> = table
                .columns
                .iter()
                .map(|column| {
                    format!(
                        "CAST({} AS TEXT) LIKE ? ESCAPE '\\'",
                        quote_identifier(&column.name)
                    )
                })
                .collect();
            // One parameter per column, so they cannot clash with a `?1` in the filter.
            parameters = vec![parameters[0].clone(); columns.len()];
            conditions.push(format!("({})", columns.join(" OR ")));
        }
        if conditions.is_empty() {
            return (String::new(), parameters);
        }
        (format!(" WHERE {}", conditions.join(" AND ")), parameters)
    }

    /// A SELECT for every matching row, without the extra key columns.
    pub fn select(&self, table: &TableInfo) -> (String, Vec<Value>) {
        self.build(table, "")
    }

    fn build(&self, table: &TableInfo, prefix: &str) -> (String, Vec<Value>) {
        let columns: Vec<_> = table
            .columns
            .iter()
            .map(|column| quote_identifier(&column.name))
            .collect();
        let (conditions, parameters) = self.conditions(table);
        let mut order = Vec::new();
        if let Some((column, direction)) = &self.sort {
            order.push(format!(
                "{} {}",
                quote_identifier(column),
                match direction {
                    Direction::Ascending => "ASC",
                    Direction::Descending => "DESC",
                }
            ));
        }
        // Without a tie-breaker, rows could repeat or go missing between pages.
        if let Some(key) = &table.row_key {
            order.extend(key.columns());
        }
        let order = if order.is_empty() {
            String::new()
        } else {
            format!(" ORDER BY {}", order.join(", "))
        };
        let sql = format!(
            "SELECT {prefix}{} FROM {}{conditions}{order}",
            columns.join(", "),
            quote_identifier(&table.name),
        );
        (sql, parameters)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Page {
    pub rows: Vec<Vec<Cell>>,
    /// The key of each row, parallel to `rows`. Empty when rows cannot be edited.
    pub keys: Vec<Vec<Value>>,
}

pub fn load_page(
    connection: &Connection,
    table: &TableInfo,
    browse: &Browse,
    page: usize,
) -> Result<Page> {
    let key = table
        .row_key
        .as_ref()
        .map(RowKey::columns)
        .unwrap_or_default();
    let prefix: String = key.iter().map(|column| format!("{column}, ")).collect();
    let (sql, mut parameters) = browse.build(table, &prefix);
    let sql = format!("{sql} LIMIT ? OFFSET ?");
    parameters.push(Value::Integer(PAGE_SIZE as i64));
    parameters.push(Value::Integer((page * PAGE_SIZE) as i64));

    let mut statement = connection.prepare(&sql)?;
    let count = statement.column_count();
    let mut rows = statement.query(params_from_iter(parameters))?;
    let mut page = Page::default();
    while let Some(row) = rows.next()? {
        if !key.is_empty() {
            page.keys.push(
                (0..key.len())
                    .map(|ix| row.get(ix))
                    .collect::<rusqlite::Result<_>>()?,
            );
        }
        page.rows.push(read_row(row, key.len()..count)?);
    }
    Ok(page)
}

pub fn count_rows(connection: &Connection, table: &TableInfo, browse: &Browse) -> Result<u64> {
    let (conditions, parameters) = browse.conditions(table);
    let sql = format!(
        "SELECT count(*) FROM {}{conditions}",
        quote_identifier(&table.name)
    );
    let count: i64 = connection.query_row(&sql, params_from_iter(parameters), |row| row.get(0))?;
    Ok(count as u64)
}

fn read_row(row: &rusqlite::Row, columns: std::ops::Range<usize>) -> rusqlite::Result<Vec<Cell>> {
    columns.map(|ix| Ok(row.get_ref(ix)?.into())).collect()
}

/// The result of one SQL statement.
#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub sql: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Cell>>,
    /// There are more rows after [`RESULT_LIMIT`].
    pub truncated: bool,
    /// Rows changed by INSERT, UPDATE or DELETE.
    pub changes: u64,
    /// This statement cannot change the database.
    pub read_only: bool,
    pub elapsed: Duration,
}

pub fn run(connection: &Connection, sql: &str) -> Result<Outcome> {
    let started = Instant::now();
    let total_before = total_changes(connection)?;
    let mut statement = connection.prepare(sql)?;
    ensure!(statement.parameter_count() == 0, tr!("error.parameters"));
    let read_only = statement.readonly();
    let columns: Vec<String> = statement.column_names().map(str::to_string).collect();

    let mut rows = Vec::new();
    let mut truncated = false;
    let mut cursor = statement.raw_query();
    // Statements that write are always read to the end, so a RETURNING with
    // many rows does not stop halfway.
    while let Some(row) = cursor.next()? {
        if rows.len() < RESULT_LIMIT {
            rows.push(read_row(row, 0..columns.len())?);
        } else {
            truncated = true;
            if read_only {
                break;
            }
        }
    }
    drop(cursor);
    drop(statement);
    Ok(Outcome {
        sql: sql.to_string(),
        columns,
        rows,
        truncated,
        changes: total_changes(connection)? - total_before,
        read_only,
        elapsed: started.elapsed(),
    })
}

fn total_changes(connection: &Connection) -> Result<u64> {
    let changes: i64 = connection.query_row("SELECT total_changes()", [], |row| row.get(0))?;
    Ok(changes as u64)
}

#[cfg(test)]
mod tests {
    use super::{super::testing::TempDatabase, *};

    fn table(connection: &Connection, name: &str) -> TableInfo {
        TableInfo::load(connection, name).unwrap()
    }

    #[test]
    fn pages_cover_every_row_once() {
        let temp = TempDatabase::new(
            "CREATE TABLE a(id INTEGER PRIMARY KEY, bucket);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1203)
             INSERT INTO a SELECT i, i % 3 FROM n;",
        );
        let connection = temp.database.reader().unwrap();
        let info = table(&connection, "a");
        let browse = Browse {
            sort: Some(("bucket".into(), Direction::Descending)),
            ..Default::default()
        };
        let mut keys = Vec::new();
        for page in 0..3 {
            let page = load_page(&connection, &info, &browse, page).unwrap();
            assert_eq!(page.rows.len(), page.keys.len());
            keys.extend(page.keys.into_iter().map(|key| match key[0] {
                Value::Integer(id) => id,
                _ => unreachable!(),
            }));
        }
        keys.sort();
        assert_eq!(keys, (1..=1203).collect::<Vec<_>>());
        assert_eq!(count_rows(&connection, &info, &browse).unwrap(), 1203);
    }

    #[test]
    fn combines_search_and_filter() {
        let temp = TempDatabase::new(
            "CREATE TABLE a(name, price);
             INSERT INTO a VALUES ('discount 50%', 10), ('discount 500', 20), ('other', 50);",
        );
        let connection = temp.database.reader().unwrap();
        let info = table(&connection, "a");
        let count = |search: &str, filter: &str| {
            let browse = Browse {
                search: search.into(),
                filter: filter.into(),
                sort: None,
            };
            let count = count_rows(&connection, &info, &browse)?;
            assert_eq!(
                load_page(&connection, &info, &browse, 0)?.rows.len() as u64,
                count
            );
            anyhow::Ok(count)
        };
        assert_eq!(count("50", "").unwrap(), 3);
        assert_eq!(count("50%", "").unwrap(), 1);
        assert_eq!(count("DISCOUNT", "price > 10").unwrap(), 1);
        assert_eq!(count("", "price > 10 OR price = 10 -- all").unwrap(), 3);
        assert!(count("", "missing = 1").is_err());
        assert!(count("", "1); DELETE FROM a; --").is_err());
        assert_eq!(count("", "").unwrap(), 3);
    }

    #[test]
    fn views_are_readable_without_keys() {
        let temp = TempDatabase::new("CREATE VIEW v AS SELECT 1 AS a, 'x' AS b");
        let connection = temp.database.reader().unwrap();
        let page = load_page(&connection, &table(&connection, "v"), &Browse::default(), 0).unwrap();
        assert_eq!(page.rows, [[Cell::Integer(1), Cell::Text("x".into())]]);
        assert!(page.keys.is_empty());
    }

    #[test]
    fn run_reports_rows_changes_and_limits() {
        let temp = TempDatabase::new("CREATE TABLE a(x)");
        let connection = temp.database.connect().unwrap();
        let numbers = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<10050)";

        let insert = run(
            &connection,
            &format!("INSERT INTO a {numbers} SELECT i FROM n RETURNING x"),
        )
        .unwrap();
        assert_eq!((insert.changes, insert.read_only), (10_050, false));
        assert!(insert.truncated && insert.rows.len() == RESULT_LIMIT);

        let select = run(&connection, "SELECT x AS one, x AS one FROM a LIMIT 2").unwrap();
        assert_eq!(select.columns, ["one", "one"]);
        assert_eq!((select.changes, select.read_only), (0, true));
        assert!(!select.truncated);

        // An earlier change count does not carry over to the next statement.
        assert_eq!(run(&connection, "CREATE TABLE b(y)").unwrap().changes, 0);
        assert!(run(&connection, "SELECT ?").is_err());
        assert!(run(&connection, "SELEC 1").is_err());
    }
}
