//! Changes to the rows of a table. Every change can be shown as SQL before it
//! runs.

use anyhow::{Context as _, Result, ensure};
use rusqlite::{params_from_iter, types::Value};

use super::{
    Session,
    d1::Client,
    schema::{ColumnInfo, RowKey, TableInfo},
    value::{quote_identifier, value_literal},
};
use crate::i18n::tr;

#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    Update {
        table: String,
        key: RowKey,
        key_values: Vec<Value>,
        column: String,
        value: Value,
    },
    Insert {
        table: String,
        /// Columns that are not listed get their default value.
        values: Vec<(String, Value)>,
    },
    Delete {
        table: String,
        key: RowKey,
        /// The key of each row.
        rows: Vec<Vec<Value>>,
    },
}

impl Edit {
    pub fn update(
        table: &TableInfo,
        key_values: Vec<Value>,
        column: &str,
        value: Value,
    ) -> Result<Self> {
        Ok(Self::Update {
            table: table.name.clone(),
            key: key(table)?,
            key_values,
            column: column.to_string(),
            value,
        })
    }

    pub fn delete(table: &TableInfo, rows: Vec<Vec<Value>>) -> Result<Self> {
        Ok(Self::Delete {
            table: table.name.clone(),
            key: key(table)?,
            rows,
        })
    }

    /// How many rows this has to change.
    fn expected(&self) -> usize {
        match self {
            Edit::Delete { rows, .. } => rows.len(),
            _ => 1,
        }
    }

    /// SQL with `?` in place of the values, and the values themselves.
    fn parts(&self) -> (String, Vec<Value>) {
        match self {
            Edit::Update {
                table,
                key,
                key_values,
                column,
                value,
            } => {
                let mut values = vec![value.clone()];
                values.extend(key_values.iter().cloned());
                let sql = format!(
                    "UPDATE {} SET {} = ? WHERE {}",
                    quote_identifier(table),
                    quote_identifier(column),
                    condition(key)
                );
                (sql, values)
            }
            Edit::Insert { table, values } if values.is_empty() => (
                format!("INSERT INTO {} DEFAULT VALUES", quote_identifier(table)),
                vec![],
            ),
            Edit::Insert { table, values } => {
                let columns: Vec<_> = values
                    .iter()
                    .map(|(column, _)| quote_identifier(column))
                    .collect();
                let sql = format!(
                    "INSERT INTO {} ({}) VALUES ({})",
                    quote_identifier(table),
                    columns.join(", "),
                    vec!["?"; values.len()].join(", ")
                );
                (sql, values.iter().map(|(_, value)| value.clone()).collect())
            }
            Edit::Delete { table, key, rows } => {
                let condition = match &rows[..] {
                    [_] => condition(key),
                    rows => one_of(key, rows.len()),
                };
                let sql = format!("DELETE FROM {} WHERE {condition}", quote_identifier(table));
                (sql, rows.concat())
            }
        }
    }

    /// The complete SQL, for people to read.
    pub fn preview(&self) -> String {
        self.with_values(value_literal) + ";"
    }

    /// The SQL with what `write` returns in place of each value.
    fn with_values(&self, mut write: impl FnMut(&Value) -> String) -> String {
        let (template, values) = self.parts();
        let mut values = values.iter();
        let mut sql = String::new();
        let mut quoted = false;
        for ch in template.chars() {
            match ch {
                // A `?` inside a quoted name is part of that name.
                '"' => {
                    quoted = !quoted;
                    sql.push(ch);
                }
                '?' if !quoted => {
                    if let Some(value) = values.next() {
                        sql.push_str(&write(value));
                    }
                }
                _ => sql.push(ch),
            }
        }
        sql
    }

    /// Runs the change and makes sure it affects exactly the rows it should.
    pub fn apply(&self, session: &mut Session) -> Result<()> {
        let connection = match session {
            Session::File(connection) => connection,
            Session::D1(client) => return self.apply_to_d1(client),
        };
        let (sql, values) = self.parts();
        let transaction = connection.transaction()?;
        let changed = transaction.execute(&sql, params_from_iter(values))?;
        ensure!(changed == self.expected(), self.conflict());
        transaction.commit()?;
        Ok(())
    }

    fn conflict(&self) -> String {
        match self.expected() {
            1 => tr!("error.row_changed"),
            _ => tr!("error.rows_changed"),
        }
    }

    /// Each key matches one row at most, so nothing has to be undone.
    fn apply_to_d1(&self, client: &Client) -> Result<()> {
        // D1 takes every parameter as text, which would turn the number 2 into
        // '2'. Text itself has to be a parameter, because SQL is limited to
        // 100 KB. There can be 100 parameters.
        const MAX_PARAMETERS: usize = 100;
        let is_text = |value: &&Value| matches!(value, Value::Text(_));
        let bind = self.parts().1.iter().filter(is_text).count() <= MAX_PARAMETERS;
        let mut texts = Vec::new();
        let sql = self.with_values(|value| match value {
            Value::Text(_) if bind => {
                texts.push(value.clone());
                "?".into()
            }
            _ => value_literal(value),
        });
        // D1 also counts the rows changed by triggers. This returns only the
        // rows of the statement itself.
        let answer = client.query(&format!("{sql} RETURNING 1"), &texts)?;
        ensure!(answer.rows.len() == self.expected(), self.conflict());
        Ok(())
    }
}

fn key(table: &TableInfo) -> Result<RowKey> {
    table
        .row_key
        .clone()
        .with_context(|| tr!("error.not_editable", name = table.name))
}

fn condition(key: &RowKey) -> String {
    key.columns()
        .iter()
        .map(|column| format!("{column} = ?"))
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// Matches any of `count` keys.
fn one_of(key: &RowKey, count: usize) -> String {
    match &key.columns()[..] {
        [column] => format!("{column} IN ({})", vec!["?"; count].join(", ")),
        columns => {
            let row = format!("({})", vec!["?"; columns.len()].join(", "));
            let rows = vec![row; count].join(", ");
            format!("({}) IN (VALUES {rows})", columns.join(", "))
        }
    }
}

/// The type chosen in the edit dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputKind {
    Text,
    Integer,
    Real,
    Null,
}

impl InputKind {
    pub const ALL: [InputKind; 4] = [
        InputKind::Text,
        InputKind::Integer,
        InputKind::Real,
        InputKind::Null,
    ];

    pub fn label(self) -> String {
        match self {
            InputKind::Text => tr!("edit.kind_text"),
            InputKind::Integer => "Integer".into(),
            InputKind::Real => "Real".into(),
            InputKind::Null => "NULL".into(),
        }
    }

    /// A first guess from the column type, following SQLite's affinity rules.
    pub fn for_column(column: &ColumnInfo) -> Self {
        let declared = column.declared_type.to_ascii_uppercase();
        if declared.contains("INT") {
            InputKind::Integer
        } else if ["REAL", "FLOA", "DOUB"]
            .iter()
            .any(|name| declared.contains(name))
        {
            InputKind::Real
        } else {
            InputKind::Text
        }
    }

    pub fn parse(self, text: &str) -> Result<Value> {
        Ok(match self {
            InputKind::Text => Value::Text(text.to_string()),
            InputKind::Null => Value::Null,
            InputKind::Integer => Value::Integer(
                text.trim()
                    .parse()
                    .with_context(|| tr!("error.expected_integer"))?,
            ),
            InputKind::Real => {
                let value: f64 = text
                    .trim()
                    .parse()
                    .with_context(|| tr!("error.expected_real"))?;
                // SQLite silently stores NaN as NULL.
                ensure!(!value.is_nan(), tr!("error.nan"));
                Value::Real(value)
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        super::{Database, d1::testing::FakeCloudflare, testing::TempDatabase},
        *,
    };

    fn count(session: &Session, sql: &str) -> i64 {
        match session.rows(sql, &[]).unwrap()[0][0] {
            Value::Integer(count) => count,
            _ => panic!("not a number"),
        }
    }

    #[test]
    fn updates_and_deletes_exactly_one_row() {
        let temp = TempDatabase::new("CREATE TABLE a(x); INSERT INTO a VALUES (1), (1), (1);");
        let mut connection = temp.database.connect().unwrap();
        let info = TableInfo::load(&connection, "a").unwrap();

        let edit = Edit::update(
            &info,
            vec![Value::Integer(2)],
            "x",
            Value::Text("it's".into()),
        )
        .unwrap();
        assert_eq!(
            edit.preview(),
            "UPDATE \"a\" SET \"x\" = 'it''s' WHERE rowid = 2;"
        );
        edit.apply(&mut connection).unwrap();
        assert_eq!(
            count(&connection, "SELECT count(*) FROM a WHERE x = 'it''s'"),
            1
        );

        let delete = Edit::delete(&info, vec![vec![Value::Integer(2)]]).unwrap();
        delete.apply(&mut connection).unwrap();
        assert_eq!(count(&connection, "SELECT count(*) FROM a"), 2);
        // That row no longer exists.
        assert!(delete.apply(&mut connection).is_err());
    }

    #[test]
    fn previews_run_the_same_as_apply() {
        let temp = TempDatabase::new(
            "CREATE TABLE \"what?\"(\"k?\" , y, z, PRIMARY KEY(\"k?\", y)) WITHOUT ROWID;
             INSERT INTO \"what?\" VALUES ('a', 1, 'old'), ('a', 2, 'old');",
        );
        let connection = temp.database.connect().unwrap();
        let info = TableInfo::load(&connection, "what?").unwrap();
        let key = vec![Value::Text("a".into()), Value::Integer(2)];
        let edit = Edit::update(&info, key, "z", Value::Text("new?".into())).unwrap();
        assert_eq!(temp.connection().execute(&edit.preview(), []).unwrap(), 1);
        assert_eq!(
            count(&connection, "SELECT y FROM \"what?\" WHERE z = 'new?'"),
            2
        );
    }

    #[test]
    fn inserts_use_defaults_for_missing_columns() {
        let temp = TempDatabase::new(
            "CREATE TABLE a(id INTEGER PRIMARY KEY, x INTEGER DEFAULT 7, needed NOT NULL DEFAULT 'w')",
        );
        let mut connection = temp.database.connect().unwrap();
        for values in [vec![], vec![("x".to_string(), Value::Text("12".into()))]] {
            Edit::Insert {
                table: "a".into(),
                values,
            }
            .apply(&mut connection)
            .unwrap();
        }
        // The text "12" becomes an integer because of the column affinity.
        assert_eq!(
            count(
                &connection,
                "SELECT sum(x) FROM a WHERE typeof(x) = 'integer'"
            ),
            19
        );
    }

    #[test]
    fn changes_d1_with_exact_types() {
        let server = FakeCloudflare::start(
            "CREATE TABLE \"what?\"(id INTEGER PRIMARY KEY, x, y DEFAULT 7);
             INSERT INTO \"what?\"(x) VALUES (1), (2);
             CREATE TABLE log(x);
             CREATE TRIGGER changed AFTER UPDATE ON \"what?\"
             BEGIN INSERT INTO log VALUES (1), (2); END;",
        );
        let locked = Database::d1(FakeCloudflare::remote());
        let mut session = locked.with_read_only(false).connect().unwrap();
        let info = TableInfo::load(&session, "what?").unwrap();
        let first = || vec![Value::Integer(1)];
        for value in [
            Value::Integer(9_007_199_254_740_993),
            Value::Real(3.0),
            Value::Text("it's 5?".into()),
            Value::Text("5".into()),
            Value::Null,
        ] {
            let edit = Edit::update(&info, first(), "x", value.clone()).unwrap();
            edit.apply(&mut session).unwrap();
            assert_eq!(
                server.text("SELECT quote(x) FROM \"what?\" WHERE id = 1"),
                value_literal(&value)
            );
        }
        assert_eq!(
            server.text("SELECT quote(x) FROM \"what?\" WHERE id = 2"),
            "2"
        );

        let insert = Edit::Insert {
            table: "what?".into(),
            values: vec![],
        };
        insert.apply(&mut session).unwrap();
        assert_eq!(
            server.text("SELECT quote(y) FROM \"what?\" WHERE id = 3"),
            "7"
        );

        let delete = Edit::delete(&info, vec![first()]).unwrap();
        // Locked databases refuse, whoever asks.
        for mut session in [locked.connect().unwrap(), locked.reader().unwrap()] {
            let error = delete.apply(&mut session).unwrap_err();
            assert_eq!(error.to_string(), tr!("d1.locked"));
        }
        delete.apply(&mut session).unwrap();
        // That row no longer exists.
        assert!(delete.apply(&mut session).is_err());
        assert_eq!(server.text("SELECT group_concat(id) FROM \"what?\""), "2,3");
    }

    #[test]
    fn deletes_several_rows_or_none() {
        let setup = "CREATE TABLE a(x); INSERT INTO a VALUES (1), (2), (3), (4);
             CREATE TABLE b(k, n, PRIMARY KEY(k, n)) WITHOUT ROWID;
             INSERT INTO b VALUES ('it''s', 1), ('it''s', 2), ('z', 1);";
        let temp = TempDatabase::new(setup);
        let server = FakeCloudflare::start(setup);
        let remote = Database::d1(FakeCloudflare::remote()).with_read_only(false);
        for mut session in [temp.database.connect().unwrap(), remote.connect().unwrap()] {
            let info = TableInfo::load(&session, "a").unwrap();
            let rows = |ids: &[i64]| ids.iter().map(|id| vec![Value::Integer(*id)]).collect();
            let edit = Edit::delete(&info, rows(&[1, 3])).unwrap();
            assert_eq!(edit.preview(), "DELETE FROM \"a\" WHERE rowid IN (1, 3);");
            edit.apply(&mut session).unwrap();
            assert_eq!(count(&session, "SELECT sum(x) FROM a"), 6);

            let info = TableInfo::load(&session, "b").unwrap();
            let key = |text: &str, n| vec![Value::Text(text.into()), Value::Integer(n)];
            let edit = Edit::delete(&info, vec![key("it's", 2), key("z", 1)]).unwrap();
            edit.apply(&mut session).unwrap();
            assert_eq!(count(&session, "SELECT n FROM b"), 1);
        }
        assert_eq!(server.text("SELECT group_concat(x) FROM a"), "2,4");

        // One of these is gone, so a file keeps the other.
        let mut session = temp.database.connect().unwrap();
        let info = TableInfo::load(&session, "a").unwrap();
        let rows = vec![vec![Value::Integer(1)], vec![Value::Integer(2)]];
        assert!(
            Edit::delete(&info, rows)
                .unwrap()
                .apply(&mut session)
                .is_err()
        );
        assert_eq!(count(&session, "SELECT count(*) FROM a"), 2);
    }

    #[test]
    fn deletes_many_text_keys_from_d1() {
        let server = FakeCloudflare::start(
            "CREATE TABLE a(k TEXT PRIMARY KEY) WITHOUT ROWID;
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 150)
             INSERT INTO a SELECT 'it''s ' || i FROM n;",
        );
        let remote = Database::d1(FakeCloudflare::remote()).with_read_only(false);
        let mut session = remote.connect().unwrap();
        let info = TableInfo::load(&session, "a").unwrap();
        let rows = (1..150).map(|i| vec![Value::Text(format!("it's {i}"))]);
        let edit = Edit::delete(&info, rows.collect()).unwrap();
        edit.apply(&mut session).unwrap();
        assert_eq!(server.text("SELECT group_concat(k) FROM a"), "it's 150");
    }

    #[test]
    fn views_cannot_be_edited() {
        let temp = TempDatabase::new("CREATE VIEW v AS SELECT 1 AS a");
        let info = TableInfo::load(&temp.database.reader().unwrap(), "v").unwrap();
        assert!(Edit::delete(&info, vec![]).is_err());
    }

    #[test]
    fn parses_input_by_chosen_kind() {
        assert_eq!(
            InputKind::Integer.parse(" 42 ").unwrap(),
            Value::Integer(42)
        );
        assert!(InputKind::Integer.parse("4.2").is_err());
        assert!(InputKind::Real.parse("NaN").is_err());
        assert_eq!(
            InputKind::Text.parse(" 42").unwrap(),
            Value::Text(" 42".into())
        );
        assert_eq!(InputKind::Null.parse("ignored").unwrap(), Value::Null);
    }
}
