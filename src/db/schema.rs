//! Reads the list of objects and the structure of tables.

use anyhow::{Context as _, Result};
use rusqlite::types::Value;

use super::{Session, value::quote_identifier};
use crate::i18n::tr;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ObjectKind {
    Table,
    View,
    Index,
    Trigger,
}

impl ObjectKind {
    pub const ALL: [ObjectKind; 4] = [
        ObjectKind::Table,
        ObjectKind::View,
        ObjectKind::Index,
        ObjectKind::Trigger,
    ];

    pub fn label(self) -> String {
        match self {
            ObjectKind::Table => tr!("object.tables"),
            ObjectKind::View => tr!("object.views"),
            ObjectKind::Index => tr!("object.indexes"),
            ObjectKind::Trigger => tr!("object.triggers"),
        }
    }

    /// Only tables and views have rows to show.
    pub fn has_rows(self) -> bool {
        matches!(self, ObjectKind::Table | ObjectKind::View)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SchemaObject {
    pub kind: ObjectKind,
    pub name: String,
    /// The table an index or trigger belongs to; same as `name` for tables and views.
    pub table: String,
    pub sql: String,
}

/// Every object with its column names, for the sidebar and for completion.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Schema {
    pub objects: Vec<SchemaObject>,
    /// The name of each table or view with its columns.
    pub columns: Vec<(String, Vec<String>)>,
}

impl Schema {
    pub fn load(session: &Session) -> Result<Self> {
        // D1 keeps its own tables, which nobody else may read.
        let visible = match session {
            Session::File(_) => "name NOT LIKE 'sqlite\\_%' ESCAPE '\\'",
            Session::D1(_) => {
                "name NOT LIKE 'sqlite\\_%' ESCAPE '\\' AND name NOT LIKE '\\_cf\\_%' ESCAPE '\\'"
            }
        };
        let objects: Vec<_> = session
            .rows(
                &format!(
                    "SELECT type, name, tbl_name, coalesce(sql, '') FROM sqlite_schema
                     WHERE type IN ('table', 'view', 'index', 'trigger') AND {visible}
                     ORDER BY name COLLATE NOCASE"
                ),
                &[],
            )?
            .iter()
            .map(|row| SchemaObject {
                kind: match text(&row[0]).as_str() {
                    "table" => ObjectKind::Table,
                    "view" => ObjectKind::View,
                    "index" => ObjectKind::Index,
                    _ => ObjectKind::Trigger,
                },
                name: text(&row[1]),
                table: text(&row[2]),
                sql: text(&row[3]),
            })
            .collect();

        let mut columns: Vec<(String, Vec<String>)> = objects
            .iter()
            .filter(|object| object.kind.has_rows())
            .map(|object| (object.name.clone(), vec![]))
            .collect();
        let every_column = session.rows(
            &format!(
                "SELECT object.name, info.name
                 FROM (SELECT name FROM sqlite_schema
                       WHERE type IN ('table', 'view') AND {visible}) AS object
                 JOIN pragma_table_xinfo(object.name) AS info
                 WHERE info.hidden <> 1 ORDER BY object.name, info.cid"
            ),
            &[],
        );
        match every_column {
            Ok(rows) => {
                for row in rows {
                    let table = text(&row[0]);
                    if let Some((_, names)) = columns.iter_mut().find(|(name, _)| *name == table) {
                        names.push(text(&row[1]));
                    }
                }
            }
            // A broken view (its table was dropped) must not keep the whole
            // database from opening, so every object gets its own chance.
            Err(_) => {
                for (table, names) in &mut columns {
                    *names = session
                        .rows(COLUMNS, &[Value::Text(table.clone())])
                        .map(|rows| rows.iter().map(|row| text(&row[0])).collect())
                        .unwrap_or_default();
                }
            }
        }
        Ok(Self { objects, columns })
    }

    pub fn of_kind(&self, kind: ObjectKind) -> impl Iterator<Item = &SchemaObject> {
        self.objects
            .iter()
            .filter(move |object| object.kind == kind)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ColumnInfo {
    pub name: String,
    pub declared_type: String,
    pub not_null: bool,
    pub default: Option<String>,
    /// Position in the primary key, from 1; 0 means it is not part of it.
    pub primary_key: u32,
    /// Generated columns cannot be written to.
    pub generated: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct IndexInfo {
    pub name: String,
    pub unique: bool,
    pub columns: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ForeignKey {
    pub columns: Vec<String>,
    pub table: String,
    pub references: Vec<String>,
    pub on_update: String,
    pub on_delete: String,
}

/// How to point at exactly one row for UPDATE and DELETE.
#[derive(Clone, Debug, PartialEq)]
pub enum RowKey {
    /// A rowid alias that no user-defined column hides.
    RowId(&'static str),
    PrimaryKey(Vec<String>),
}

impl RowKey {
    pub fn columns(&self) -> Vec<String> {
        match self {
            RowKey::RowId(alias) => vec![(*alias).to_string()],
            RowKey::PrimaryKey(columns) => {
                columns.iter().map(|name| quote_identifier(name)).collect()
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TableInfo {
    pub name: String,
    pub kind: ObjectKind,
    pub sql: String,
    pub columns: Vec<ColumnInfo>,
    pub indexes: Vec<IndexInfo>,
    pub foreign_keys: Vec<ForeignKey>,
    /// `None` means rows cannot be changed (views, virtual tables and so on).
    pub row_key: Option<RowKey>,
}

impl TableInfo {
    pub fn load(session: &Session, name: &str) -> Result<Self> {
        let table = || Value::Text(name.to_string());
        let results = session.batch(&[
            (
                "SELECT type, coalesce(sql, '') FROM sqlite_schema
                 WHERE name = ?1 AND type IN ('table', 'view')",
                vec![table()],
            ),
            (COLUMNS, vec![table()]),
            // 'table', 'view', 'virtual' or 'shadow'.
            (
                "SELECT type, wr FROM pragma_table_list WHERE schema = 'main' AND name = ?1",
                vec![table()],
            ),
            (
                "SELECT list.name, list.\"unique\", coalesce(info.name, ?2)
                 FROM pragma_index_list(?1) AS list JOIN pragma_index_info(list.name) AS info
                 ORDER BY list.name, info.seqno",
                vec![table(), Value::Text(tr!("object.expression"))],
            ),
            (
                // Without column names, the key points at the primary key.
                "SELECT id, \"table\", \"from\", coalesce(\"to\", (
                     SELECT name FROM pragma_table_info(link.\"table\") WHERE pk = link.seq + 1
                 )), on_update, on_delete
                 FROM pragma_foreign_key_list(?1) AS link ORDER BY id, seq",
                vec![table()],
            ),
        ])?;
        let [object, columns, listed, indexes, foreign_keys] = &results[..] else {
            unreachable!("one result per query");
        };
        let object = object
            .first()
            .with_context(|| tr!("error.table_gone", name = name))?;
        let columns: Vec<_> = columns.iter().map(|row| column(row)).collect();
        let row_key = listed
            .first()
            .filter(|row| text(&row[0]) == "table")
            .and_then(|row| row_key(&columns, integer(&row[1]) != 0));

        Ok(Self {
            name: name.to_string(),
            kind: if text(&object[0]) == "view" {
                ObjectKind::View
            } else {
                ObjectKind::Table
            },
            sql: text(&object[1]),
            row_key,
            indexes: group_indexes(indexes),
            foreign_keys: group_foreign_keys(foreign_keys),
            columns,
        })
    }

    pub fn is_editable(&self) -> bool {
        self.row_key.is_some()
    }
}

fn row_key(columns: &[ColumnInfo], without_rowid: bool) -> Option<RowKey> {
    if !without_rowid {
        let alias = ["rowid", "_rowid_", "oid"].into_iter().find(|alias| {
            !columns
                .iter()
                .any(|column| column.name.eq_ignore_ascii_case(alias))
        });
        if let Some(alias) = alias {
            return Some(RowKey::RowId(alias));
        }
    }
    // Primary key columns of an ordinary table may hold repeated NULLs, so
    // only WITHOUT ROWID tables guarantee a unique key.
    if !without_rowid {
        return None;
    }
    let mut key: Vec<_> = columns
        .iter()
        .filter(|column| column.primary_key > 0)
        .collect();
    key.sort_by_key(|column| column.primary_key);
    (!key.is_empty())
        .then(|| RowKey::PrimaryKey(key.into_iter().map(|column| column.name.clone()).collect()))
}

/// hidden: 0 normal, 1 hidden in a virtual table, 2 and 3 generated.
const COLUMNS: &str = "SELECT name, type, \"notnull\", dflt_value, pk, hidden
     FROM pragma_table_xinfo(?1) WHERE hidden <> 1 ORDER BY cid";

/// One row of [`COLUMNS`].
fn column(row: &[Value]) -> ColumnInfo {
    ColumnInfo {
        name: text(&row[0]),
        declared_type: text(&row[1]),
        not_null: integer(&row[2]) != 0,
        default: optional_text(&row[3]),
        primary_key: integer(&row[4]) as u32,
        generated: integer(&row[5]) != 0,
    }
}

/// The rows hold one column of an index each, sorted by index.
fn group_indexes(rows: &[Vec<Value>]) -> Vec<IndexInfo> {
    rows.chunk_by(|a, b| a[0] == b[0])
        .map(|rows| IndexInfo {
            name: text(&rows[0][0]),
            unique: integer(&rows[0][1]) != 0,
            columns: rows.iter().map(|row| text(&row[2])).collect(),
        })
        .collect()
}

/// The rows hold one column of a foreign key each, sorted by key.
fn group_foreign_keys(rows: &[Vec<Value>]) -> Vec<ForeignKey> {
    rows.chunk_by(|a, b| a[0] == b[0])
        .map(|rows| ForeignKey {
            table: text(&rows[0][1]),
            columns: rows.iter().map(|row| text(&row[2])).collect(),
            // Empty when the other table does not exist.
            references: rows
                .iter()
                .filter_map(|row| optional_text(&row[3]))
                .collect(),
            on_update: text(&rows[0][4]),
            on_delete: text(&rows[0][5]),
        })
        .collect()
}

fn optional_text(value: &Value) -> Option<String> {
    match value {
        Value::Text(text) => Some(text.clone()),
        _ => None,
    }
}

fn text(value: &Value) -> String {
    optional_text(value).unwrap_or_default()
}

fn integer(value: &Value) -> i64 {
    match value {
        Value::Integer(value) => *value,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::{super::testing::TempDatabase, *};

    #[test]
    fn loads_objects_and_survives_broken_views() {
        let temp = TempDatabase::new(
            "CREATE TABLE a(id INTEGER PRIMARY KEY, name TEXT);
             CREATE TABLE temporary(x);
             CREATE VIEW broken AS SELECT x FROM temporary;
             CREATE INDEX a_name ON a(name);
             CREATE TRIGGER t AFTER INSERT ON a BEGIN SELECT 1; END;
             PRAGMA legacy_alter_table = ON;
             DROP TABLE temporary;",
        );
        let schema = Schema::load(&temp.database.reader().unwrap()).unwrap();
        for kind in ObjectKind::ALL {
            assert_eq!(schema.of_kind(kind).count(), 1, "{kind:?}");
        }
        assert_eq!(
            schema.columns[0],
            ("a".into(), vec!["id".into(), "name".into()])
        );
        assert_eq!(schema.columns[1], ("broken".into(), vec![]));
        assert_eq!(schema.of_kind(ObjectKind::Index).next().unwrap().table, "a");
    }

    #[test]
    fn picks_a_key_that_identifies_one_row() {
        let temp = TempDatabase::new(
            "CREATE TABLE ordinary(a);
             CREATE TABLE hidden_one(rowid TEXT, b);
             CREATE TABLE hidden_all(rowid, oid, _rowid_ PRIMARY KEY);
             CREATE TABLE without(x, y, z, PRIMARY KEY(y, x)) WITHOUT ROWID;
             CREATE VIEW v AS SELECT * FROM ordinary;",
        );
        let connection = temp.database.reader().unwrap();
        let key = |name: &str| TableInfo::load(&connection, name).unwrap().row_key;
        assert_eq!(key("ordinary"), Some(RowKey::RowId("rowid")));
        assert_eq!(key("hidden_one"), Some(RowKey::RowId("_rowid_")));
        assert_eq!(key("hidden_all"), None);
        assert_eq!(
            key("without"),
            Some(RowKey::PrimaryKey(vec!["y".into(), "x".into()]))
        );
        assert_eq!(key("v"), None);
        assert!(TableInfo::load(&connection, "missing").is_err());
    }

    #[test]
    fn reads_columns_indexes_and_foreign_keys() {
        let temp = TempDatabase::new(
            "CREATE TABLE parent(a, b, PRIMARY KEY(a, b));
             CREATE TABLE child(
                id INTEGER PRIMARY KEY, a NOT NULL DEFAULT 'x', b,
                doubled AS (id * 2),
                FOREIGN KEY(a, b) REFERENCES parent(a, b) ON DELETE CASCADE);
             CREATE UNIQUE INDEX child_a ON child(a, b);",
        );
        let info = TableInfo::load(&temp.database.reader().unwrap(), "child").unwrap();
        assert_eq!(info.columns.len(), 4);
        assert!(info.columns[1].not_null && info.columns[3].generated);
        assert_eq!(info.columns[1].default.as_deref(), Some("'x'"));
        assert_eq!(info.indexes[0].columns, ["a", "b"]);
        assert!(info.indexes[0].unique);
        assert_eq!(info.foreign_keys.len(), 1);
        assert_eq!(info.foreign_keys[0].references, ["a", "b"]);
        assert_eq!(info.foreign_keys[0].on_delete, "CASCADE");
    }
}
