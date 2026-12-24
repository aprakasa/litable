//! Reads the list of objects and the structure of tables.

use anyhow::{Context as _, Result};
use rusqlite::{Connection, OptionalExtension as _};

use super::value::quote_identifier;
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
    pub fn load(connection: &Connection) -> Result<Self> {
        let objects = connection
            .prepare(
                "SELECT type, name, tbl_name, coalesce(sql, '') FROM sqlite_schema
                 WHERE type IN ('table', 'view', 'index', 'trigger')
                   AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'
                 ORDER BY name COLLATE NOCASE",
            )?
            .query_map([], |row| {
                let kind = match row.get_ref(0)?.as_str()? {
                    "table" => ObjectKind::Table,
                    "view" => ObjectKind::View,
                    "index" => ObjectKind::Index,
                    _ => ObjectKind::Trigger,
                };
                Ok(SchemaObject {
                    kind,
                    name: row.get(1)?,
                    table: row.get(2)?,
                    sql: row.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let columns = objects
            .iter()
            .filter(|object| object.kind.has_rows())
            .map(|object| {
                // A broken view (its table was dropped) must not keep the whole
                // database from opening.
                let names = columns(connection, &object.name)
                    .map(|columns| columns.into_iter().map(|column| column.name).collect())
                    .unwrap_or_default();
                (object.name.clone(), names)
            })
            .collect();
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
    pub fn load(connection: &Connection, name: &str) -> Result<Self> {
        let (kind, sql) = connection
            .query_row(
                "SELECT type, coalesce(sql, '') FROM sqlite_schema
                 WHERE name = ?1 AND type IN ('table', 'view')",
                [name],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?
            .with_context(|| tr!("error.table_gone", name = name))?;
        let kind = if kind == "view" {
            ObjectKind::View
        } else {
            ObjectKind::Table
        };

        let columns = columns(connection, name)?;
        // 'table', 'view', 'virtual' or 'shadow'.
        let (list_type, without_rowid) = connection
            .query_row(
                "SELECT type, wr FROM pragma_table_list WHERE schema = 'main' AND name = ?1",
                [name],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
            )
            .optional()?
            .unwrap_or_default();
        let row_key = (list_type == "table")
            .then(|| row_key(&columns, without_rowid))
            .flatten();

        Ok(Self {
            name: name.to_string(),
            kind,
            sql,
            row_key,
            indexes: indexes(connection, name)?,
            foreign_keys: foreign_keys(connection, name)?,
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

fn columns(connection: &Connection, table: &str) -> Result<Vec<ColumnInfo>> {
    // hidden: 0 normal, 1 hidden in a virtual table, 2 and 3 generated.
    Ok(connection
        .prepare(
            "SELECT name, type, \"notnull\", dflt_value, pk, hidden
             FROM pragma_table_xinfo(?1) WHERE hidden <> 1 ORDER BY cid",
        )?
        .query_map([table], |row| {
            Ok(ColumnInfo {
                name: row.get(0)?,
                declared_type: row.get(1)?,
                not_null: row.get(2)?,
                default: row.get(3)?,
                primary_key: row.get(4)?,
                generated: row.get::<_, i64>(5)? != 0,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

fn indexes(connection: &Connection, table: &str) -> Result<Vec<IndexInfo>> {
    let indexes = connection
        .prepare("SELECT name, \"unique\" FROM pragma_index_list(?1) ORDER BY name")?
        .query_map([table], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<(String, bool)>>>()?;
    indexes
        .into_iter()
        .map(|(name, unique)| {
            let columns = connection
                .prepare("SELECT coalesce(name, ?2) FROM pragma_index_info(?1) ORDER BY seqno")?
                .query_map([&name, &tr!("object.expression")], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(IndexInfo {
                name,
                unique,
                columns,
            })
        })
        .collect()
}

fn foreign_keys(connection: &Connection, table: &str) -> Result<Vec<ForeignKey>> {
    let mut statement = connection.prepare(
        "SELECT id, \"table\", \"from\", \"to\", on_update, on_delete
         FROM pragma_foreign_key_list(?1) ORDER BY id, seq",
    )?;
    let mut rows = statement.query([table])?;
    let mut keys: Vec<(i64, ForeignKey)> = Vec::new();
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let column: String = row.get(2)?;
        let reference: Option<String> = row.get(3)?;
        if keys.last().is_none_or(|(last, _)| *last != id) {
            keys.push((
                id,
                ForeignKey {
                    columns: vec![],
                    table: row.get(1)?,
                    references: vec![],
                    on_update: row.get(4)?,
                    on_delete: row.get(5)?,
                },
            ));
        }
        if let Some((_, key)) = keys.last_mut() {
            key.columns.push(column);
            key.references.extend(reference);
        }
    }
    Ok(keys.into_iter().map(|(_, key)| key).collect())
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
