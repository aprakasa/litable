//! Writes query results to a file row by row, without holding them all in memory.

use std::{
    ffi::OsString,
    fs::File,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, ensure};
use rusqlite::{
    Connection, params_from_iter,
    types::{Value, ValueRef},
};
use serde_json::{Map, Number, Value as Json};

use super::value::{format_real, hex, quote_identifier, sql_literal};
use crate::i18n::tr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Csv,
    Json,
    Sql,
}

impl Format {
    pub const ALL: [Format; 3] = [Format::Csv, Format::Json, Format::Sql];

    pub fn label(self) -> &'static str {
        match self {
            Format::Csv => "CSV",
            Format::Json => "JSON",
            Format::Sql => "SQL (INSERT)",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Format::Csv => "csv",
            Format::Json => "json",
            Format::Sql => "sql",
        }
    }
}

/// The query to export, and the table name used by the SQL format.
#[derive(Clone, Debug)]
pub struct Source {
    pub sql: String,
    pub parameters: Vec<Value>,
    pub table: String,
}

/// Returns the number of rows written.
///
/// Data goes to a temporary file first, so a failed or cancelled export
/// never damages an existing file at the destination.
pub fn export(
    connection: &Connection,
    source: &Source,
    format: Format,
    path: &Path,
) -> Result<u64> {
    let mut name = OsString::from(
        path.file_name()
            .with_context(|| tr!("error.invalid_file_name"))?,
    );
    name.push(".partial");
    let temporary: PathBuf = path.with_file_name(name);
    let result = write_file(connection, source, format, &temporary)
        .and_then(|count| {
            std::fs::rename(&temporary, path)?;
            Ok(count)
        })
        .with_context(|| tr!("error.export_failed", path = path.display()));
    if result.is_err() {
        _ = std::fs::remove_file(&temporary);
    }
    result
}

fn write_file(
    connection: &Connection,
    source: &Source,
    format: Format,
    path: &Path,
) -> Result<u64> {
    let mut writer = BufWriter::new(File::create(path)?);
    let count = write(connection, source, format, &mut writer)?;
    writer.into_inner()?.sync_all()?;
    Ok(count)
}

fn write(
    connection: &Connection,
    source: &Source,
    format: Format,
    writer: &mut impl Write,
) -> Result<u64> {
    let mut statement = connection.prepare(&source.sql)?;
    ensure!(statement.readonly(), tr!("error.export_read_only"));
    let columns: Vec<String> = statement.column_names().map(str::to_string).collect();
    let mut rows = statement.query(params_from_iter(&source.parameters))?;
    let mut count = 0;
    match format {
        Format::Csv => {
            let mut csv = csv::Writer::from_writer(writer);
            csv.write_record(&columns)?;
            while let Some(row) = rows.next()? {
                for ix in 0..columns.len() {
                    match row.get_ref(ix)? {
                        ValueRef::Text(bytes) => csv.write_field(bytes)?,
                        value => csv.write_field(csv_field(value))?,
                    }
                }
                csv.write_record(None::<&[u8]>)?;
                count += 1;
            }
            csv.flush()?;
        }
        Format::Json => {
            let keys = unique_names(&columns);
            writer.write_all(b"[")?;
            while let Some(row) = rows.next()? {
                writer.write_all(if count == 0 { b"\n  " } else { b",\n  " })?;
                let mut object = Map::new();
                for (ix, key) in keys.iter().enumerate() {
                    object.insert(key.clone(), json(row.get_ref(ix)?));
                }
                serde_json::to_writer(&mut *writer, &object)?;
                count += 1;
            }
            writer.write_all(b"\n]\n")?;
        }
        Format::Sql => {
            let names: Vec<_> = columns.iter().map(|name| quote_identifier(name)).collect();
            let head = format!(
                "INSERT INTO {} ({}) VALUES (",
                quote_identifier(&source.table),
                names.join(", ")
            );
            writeln!(writer, "BEGIN;")?;
            while let Some(row) = rows.next()? {
                let values = (0..columns.len())
                    .map(|ix| Ok(sql_literal(row.get_ref(ix)?)))
                    .collect::<Result<Vec<_>>>()?;
                writeln!(writer, "{head}{});", values.join(", "))?;
                count += 1;
            }
            writeln!(writer, "COMMIT;")?;
        }
    }
    Ok(count)
}

fn csv_field(value: ValueRef<'_>) -> String {
    match value {
        ValueRef::Null | ValueRef::Text(_) => String::new(),
        ValueRef::Integer(value) => value.to_string(),
        ValueRef::Real(value) => format_real(value),
        ValueRef::Blob(bytes) => hex(bytes),
    }
}

fn json(value: ValueRef<'_>) -> Json {
    match value {
        ValueRef::Null => Json::Null,
        ValueRef::Integer(value) => value.into(),
        ValueRef::Real(value) => Number::from_f64(value).map_or(Json::Null, Json::Number),
        ValueRef::Text(bytes) => String::from_utf8_lossy(bytes).into_owned().into(),
        ValueRef::Blob(bytes) => hex(bytes).into(),
    }
}

/// A JSON object must not lose a column just because two share a name.
fn unique_names(columns: &[String]) -> Vec<String> {
    let mut names: Vec<String> = Vec::with_capacity(columns.len());
    for column in columns {
        let mut name = column.clone();
        let mut suffix = 2;
        while names.contains(&name) {
            name = format!("{column}_{suffix}");
            suffix += 1;
        }
        names.push(name);
    }
    names
}

#[cfg(test)]
mod tests {
    use super::{super::testing::TempDatabase, *};

    const DATA: &str = "CREATE TABLE a(i, r, t, b);
        INSERT INTO a VALUES (1, 2.0, 'comma, \"quote\"\nline', X'00FF'), (NULL, 0.5, '', NULL);";

    fn source(sql: &str) -> Source {
        Source {
            sql: sql.into(),
            parameters: vec![],
            table: "a".into(),
        }
    }

    fn export_text(sql: &str, format: Format) -> String {
        let temp = TempDatabase::new(DATA);
        let path = temp.file("result");
        let count = export(
            &temp.database.reader().unwrap(),
            &source(sql),
            format,
            &path,
        )
        .unwrap();
        assert_eq!(count, 2);
        std::fs::read_to_string(path).unwrap()
    }

    #[test]
    fn writes_csv() {
        assert_eq!(
            export_text("SELECT * FROM a", Format::Csv),
            "i,r,t,b\n1,2.0,\"comma, \"\"quote\"\"\nline\",00FF\n,0.5,,\n"
        );
    }

    #[test]
    fn writes_json_and_keeps_duplicate_columns() {
        let text = export_text("SELECT i, i, t FROM a", Format::Json);
        let json: Json = serde_json::from_str(&text).unwrap();
        assert_eq!(json[0]["i"], 1);
        assert_eq!(json[0]["i_2"], 1);
        assert_eq!(json[1]["i"], Json::Null);
    }

    #[test]
    fn sql_export_recreates_the_data() {
        let sql = export_text("SELECT * FROM a", Format::Sql);
        let temp = TempDatabase::new(&format!("CREATE TABLE a(i, r, t, b); {sql}"));
        let again = temp.file("again.sql");
        export(
            &temp.database.reader().unwrap(),
            &source("SELECT * FROM a"),
            Format::Sql,
            &again,
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(again).unwrap(), sql);
    }

    #[test]
    fn failures_keep_the_existing_file() {
        let temp = TempDatabase::new(DATA);
        let path = temp.file("important.csv");
        std::fs::write(&path, "old data").unwrap();
        let connection = temp.database.connect().unwrap();
        for sql in [
            // Fails on the second row, after part of the file was written.
            "SELECT CASE WHEN i IS NULL THEN abs(-9223372036854775808) ELSE i END FROM a",
            "DELETE FROM a RETURNING i",
        ] {
            assert!(export(&connection, &source(sql), Format::Csv, &path).is_err());
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old data");
        assert!(!temp.file("important.csv.partial").exists());
    }
}
