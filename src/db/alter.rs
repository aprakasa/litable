//! Creates and changes tables. Like an edit, every change can be shown as SQL
//! before it runs.
//!
//! Only what SQLite can do with one statement is offered. Anything else would
//! have to copy the whole table.

use anyhow::{Result, ensure};

use super::{
    Session,
    value::{quote_identifier, quote_text},
};
use crate::i18n::tr;

/// The types a new column can have.
pub const KINDS: [&str; 5] = ["INTEGER", "TEXT", "REAL", "NUMERIC", "BLOB"];

/// A column that does not exist yet.
#[derive(Clone, Debug, PartialEq)]
pub struct NewColumn {
    pub name: String,
    pub kind: &'static str,
    pub primary_key: bool,
    pub not_null: bool,
    /// As typed; empty for none.
    pub default: String,
}

impl NewColumn {
    pub fn new(name: impl Into<String>, kind: &'static str) -> Self {
        Self {
            name: name.into(),
            kind,
            primary_key: false,
            not_null: false,
            default: String::new(),
        }
    }

    fn sql(&self) -> String {
        let mut sql = format!("{} {}", quote_identifier(self.name.trim()), self.kind);
        if self.not_null {
            sql += " NOT NULL";
        }
        if !self.default.trim().is_empty() {
            sql += " DEFAULT ";
            sql += &default_sql(self.default.trim());
        }
        sql
    }
}

/// Numbers, keywords, quoted text and expressions in parentheses are SQL already.
/// Anything else is meant as text.
fn default_sql(text: &str) -> String {
    const KEYWORDS: [&str; 6] = [
        "NULL",
        "TRUE",
        "FALSE",
        "CURRENT_TIME",
        "CURRENT_DATE",
        "CURRENT_TIMESTAMP",
    ];
    let is_number = text.parse::<f64>().is_ok_and(f64::is_finite);
    let is_keyword = KEYWORDS.iter().any(|word| text.eq_ignore_ascii_case(word));
    let is_enclosed =
        |open, close| text.len() > 1 && text.starts_with(open) && text.ends_with(close);
    if is_number || is_keyword || is_enclosed('\'', '\'') || is_enclosed('(', ')') {
        text.to_owned()
    } else {
        quote_text(text)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    CreateTable {
        table: String,
        columns: Vec<NewColumn>,
    },
    RenameTable {
        table: String,
        name: String,
    },
    DropTable {
        table: String,
    },
    AddColumn {
        table: String,
        column: NewColumn,
    },
    RenameColumn {
        table: String,
        column: String,
        name: String,
    },
    DropColumn {
        table: String,
        column: String,
    },
}

impl Change {
    /// The complete SQL.
    pub fn sql(&self) -> String {
        let alter = |table: &str| format!("ALTER TABLE {}", quote_identifier(table));
        match self {
            Change::CreateTable { table, columns } => create_table(table, columns),
            Change::RenameTable { table, name } => {
                format!("{} RENAME TO {};", alter(table), new_name(name))
            }
            Change::DropTable { table } => format!("DROP TABLE {};", quote_identifier(table)),
            Change::AddColumn { table, column } => {
                format!("{} ADD COLUMN {};", alter(table), column.sql())
            }
            Change::RenameColumn {
                table,
                column,
                name,
            } => format!(
                "{} RENAME COLUMN {} TO {};",
                alter(table),
                quote_identifier(column),
                new_name(name)
            ),
            Change::DropColumn { table, column } => {
                format!("{} DROP COLUMN {};", alter(table), quote_identifier(column))
            }
        }
    }

    /// SQLite would accept an empty name.
    pub fn check(&self) -> Result<()> {
        let is_named = match self {
            Change::CreateTable { table, columns } => {
                let mut names = columns.iter().map(|column| &column.name);
                !table.trim().is_empty() && names.all(|name| !name.trim().is_empty())
            }
            Change::RenameTable { name, .. } | Change::RenameColumn { name, .. } => {
                !name.trim().is_empty()
            }
            Change::AddColumn { column, .. } => !column.name.trim().is_empty(),
            Change::DropTable { .. } | Change::DropColumn { .. } => true,
        };
        ensure!(is_named, tr!("schema.no_name"));
        Ok(())
    }

    pub fn apply(&self, session: &Session) -> Result<()> {
        self.check()?;
        match session {
            Session::File(connection) => connection.execute_batch(&self.sql())?,
            Session::D1(client) => _ = client.query(&self.sql(), &[])?,
        }
        Ok(())
    }
}

fn new_name(name: &str) -> String {
    quote_identifier(name.trim())
}

fn create_table(table: &str, columns: &[NewColumn]) -> String {
    let keys: Vec<_> = columns.iter().filter(|column| column.primary_key).collect();
    let mut lines: Vec<_> = columns
        .iter()
        .map(|column| {
            // Written like this, an INTEGER key numbers the rows by itself.
            let single = column.primary_key && keys.len() == 1;
            column.sql() + if single { " PRIMARY KEY" } else { "" }
        })
        .collect();
    if keys.len() > 1 {
        let keys: Vec<_> = keys.iter().map(|column| new_name(&column.name)).collect();
        lines.push(format!("PRIMARY KEY ({})", keys.join(", ")));
    }
    format!(
        "CREATE TABLE {} (\n  {}\n);",
        new_name(table),
        lines.join(",\n  ")
    )
}

#[cfg(test)]
mod tests {
    use super::{
        super::{Database, d1::testing::FakeCloudflare, schema::TableInfo, testing::TempDatabase},
        *,
    };

    #[test]
    fn creates_and_changes_a_table() {
        let temp = TempDatabase::new("");
        let _server = FakeCloudflare::start("");
        let remote = Database::d1(FakeCloudflare::remote()).with_read_only(false);
        for session in [temp.database.connect().unwrap(), remote.connect().unwrap()] {
            let apply = |change: Change| change.apply(&session).unwrap();
            let mut id = NewColumn::new("id", "INTEGER");
            id.primary_key = true;
            let mut name = NewColumn::new(" full name ", "TEXT");
            name.not_null = true;
            name.default = "it's new?".into();
            let create = Change::CreateTable {
                table: "people".into(),
                columns: vec![id, name],
            };
            assert_eq!(
                create.sql(),
                "CREATE TABLE \"people\" (\n  \"id\" INTEGER PRIMARY KEY,\n  \
                 \"full name\" TEXT NOT NULL DEFAULT 'it''s new?'\n);"
            );
            apply(create);
            apply(Change::RenameTable {
                table: "people".into(),
                name: "persons".into(),
            });
            let table = || "persons".to_owned();
            apply(Change::AddColumn {
                table: table(),
                column: NewColumn::new("age", "INTEGER"),
            });
            apply(Change::RenameColumn {
                table: table(),
                column: "full name".into(),
                name: "name".into(),
            });
            apply(Change::DropColumn {
                table: table(),
                column: "age".into(),
            });
            let info = TableInfo::load(&session, "persons").unwrap();
            let names: Vec<_> = info.columns.iter().map(|column| &column.name[..]).collect();
            assert_eq!(names, ["id", "name"]);
            assert_eq!(info.columns[1].default.as_deref(), Some("'it''s new?'"));
            apply(Change::DropTable { table: table() });
            assert!(TableInfo::load(&session, "persons").is_err());
        }
    }

    #[test]
    fn several_keys_become_one_constraint() {
        let mut columns = vec![NewColumn::new("a", "TEXT"), NewColumn::new("b", "TEXT")];
        for column in &mut columns {
            column.primary_key = true;
        }
        let table = "t".to_owned();
        let sql = Change::CreateTable { table, columns }.sql();
        assert!(
            sql.ends_with(",\n  PRIMARY KEY (\"a\", \"b\")\n);"),
            "{sql}"
        );
    }

    #[test]
    fn writes_defaults_as_sql() {
        for sql in ["0", "-1.5", "null", "CURRENT_TIMESTAMP", "'a'", "(1 + 2)"] {
            assert_eq!(default_sql(sql), sql);
        }
        for (text, sql) in [
            ("new", "'new'"),
            ("it's", "'it''s'"),
            ("nan", "'nan'"),
            ("'", "''''"),
        ] {
            assert_eq!(default_sql(text), sql);
        }
    }

    #[test]
    fn refuses_empty_names() {
        let table = "a".to_owned();
        let name = "  ".to_owned();
        assert!(Change::RenameTable { table, name }.check().is_err());
        let columns = vec![NewColumn::new("", "TEXT")];
        let table = "a".to_owned();
        assert!(Change::CreateTable { table, columns }.check().is_err());
    }
}
