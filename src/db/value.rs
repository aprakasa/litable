//! Cell values as shown in a grid.

use crate::i18n::{self};
use rusqlite::types::{Value, ValueRef};

/// BLOBs can be huge; only the start is kept for the preview.
const BLOB_HEAD: usize = 4096;
/// The longest text drawn in one cell.
const PREVIEW_CHARS: usize = 200;

#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Blob { head: Vec<u8>, len: usize },
}

impl Cell {
    pub fn is_null(&self) -> bool {
        matches!(self, Cell::Null)
    }

    pub fn is_number(&self) -> bool {
        matches!(self, Cell::Integer(_) | Cell::Real(_))
    }

    /// The SQLite storage class, as returned by `typeof()`.
    pub fn type_name(&self) -> &'static str {
        match self {
            Cell::Null => "null",
            Cell::Integer(_) => "integer",
            Cell::Real(_) => "real",
            Cell::Text(_) => "text",
            Cell::Blob { .. } => "blob",
        }
    }

    /// The cell as SQL. `None` for NULL, which equals nothing, and for a BLOB, of
    /// which only the start is known.
    pub fn literal(&self) -> Option<String> {
        match self {
            Cell::Null | Cell::Blob { .. } => None,
            Cell::Integer(value) => Some(sql_literal(ValueRef::Integer(*value))),
            Cell::Real(value) => Some(sql_literal(ValueRef::Real(*value))),
            Cell::Text(text) => Some(sql_literal(ValueRef::Text(text.as_bytes()))),
        }
    }

    /// One line of text for a grid cell.
    pub fn preview(&self) -> String {
        match self {
            Cell::Text(text) => {
                let mut preview: String = text
                    .chars()
                    .take(PREVIEW_CHARS)
                    .map(|ch| if ch.is_control() { ' ' } else { ch })
                    .collect();
                if text.chars().nth(PREVIEW_CHARS).is_some() {
                    preview.push('…');
                }
                preview
            }
            _ => self.full(),
        }
    }

    /// The full text, for copying or reading in the row panel.
    pub fn full(&self) -> String {
        match self {
            Cell::Null => "NULL".into(),
            Cell::Integer(value) => value.to_string(),
            Cell::Real(value) => format_real(*value),
            Cell::Text(text) => text.clone(),
            Cell::Blob { len, .. } => format!("BLOB ({})", format_bytes(*len as u64)),
        }
    }
}

impl From<&Value> for Cell {
    fn from(value: &Value) -> Self {
        ValueRef::from(value).into()
    }
}

impl From<ValueRef<'_>> for Cell {
    fn from(value: ValueRef<'_>) -> Self {
        match value {
            ValueRef::Null => Cell::Null,
            ValueRef::Integer(value) => Cell::Integer(value),
            ValueRef::Real(value) => Cell::Real(value),
            ValueRef::Text(bytes) => Cell::Text(String::from_utf8_lossy(bytes).into_owned()),
            ValueRef::Blob(bytes) => Cell::Blob {
                head: bytes[..bytes.len().min(BLOB_HEAD)].to_vec(),
                len: bytes.len(),
            },
        }
    }
}

/// Real numbers always have a decimal point or an exponent, so they cannot be
/// mistaken for integers.
pub fn format_real(value: f64) -> String {
    format!("{value:?}")
}

pub fn quote_identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

pub fn quote_text(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut hex, byte| {
            _ = write!(hex, "{byte:02X}");
            hex
        })
}

/// A SQL literal for any value.
pub fn sql_literal(value: ValueRef<'_>) -> String {
    match value {
        ValueRef::Null => "NULL".into(),
        ValueRef::Integer(value) => value.to_string(),
        // SQLite has no literal for infinity; this number overflows to Inf.
        ValueRef::Real(value) if value == f64::INFINITY => "9e999".into(),
        ValueRef::Real(value) if value == f64::NEG_INFINITY => "-9e999".into(),
        ValueRef::Real(value) => format_real(value),
        // Text literals stop at NUL, so such text is written as hex.
        ValueRef::Text(bytes) if bytes.contains(&0) => {
            format!("CAST(X'{}' AS TEXT)", hex(bytes))
        }
        ValueRef::Text(bytes) => quote_text(&String::from_utf8_lossy(bytes)),
        ValueRef::Blob(bytes) => format!("X'{}'", hex(bytes)),
    }
}

/// Reads what SQLite's `quote()` returns. `None` when it is something else.
pub fn parse_literal(literal: &str) -> Option<Value> {
    if literal == "NULL" {
        return Some(Value::Null);
    }
    if let Some(text) = literal.strip_prefix('\'') {
        return Some(Value::Text(text.strip_suffix('\'')?.replace("''", "'")));
    }
    if let Some(digits) = literal.strip_prefix("X'") {
        let digits = digits.strip_suffix('\'')?.as_bytes();
        return digits
            .chunks(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
            .collect::<Option<_>>()
            .map(Value::Blob);
    }
    if let Ok(value) = literal.parse() {
        return Some(Value::Integer(value));
    }
    literal.parse().ok().map(Value::Real)
}

pub fn value_literal(value: &Value) -> String {
    sql_literal(ValueRef::from(value))
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut size = bytes as f64 / 1024.;
    let mut unit = 0;
    while size >= 1024. && unit < UNITS.len() - 1 {
        size /= 1024.;
        unit += 1;
    }
    format!("{} {}", format_decimal(size, 1), UNITS[unit])
}

pub fn format_decimal(value: f64, digits: usize) -> String {
    let separator = i18n::current().decimal_separator().to_string();
    format!("{value:.digits$}").replace('.', &separator)
}

/// Groups thousands the way the current language does: `12,345` or `12.345`.
pub fn format_count(count: u64) -> String {
    let separator = i18n::current().thousands_separator();
    let digits = count.to_string();
    let mut formatted = String::with_capacity(digits.len() + digits.len() / 3);
    for (ix, digit) in digits.chars().enumerate() {
        if ix > 0 && (digits.len() - ix).is_multiple_of(3) {
            formatted.push(separator);
        }
        formatted.push(digit);
    }
    formatted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_names_and_text() {
        assert_eq!(quote_identifier("a\"b"), "\"a\"\"b\"");
        assert_eq!(quote_text("Jum'at"), "'Jum''at'");
    }

    #[test]
    fn literals_round_trip_through_sqlite() {
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        for value in [
            Value::Null,
            Value::Integer(i64::MIN),
            Value::Real(1.0),
            Value::Real(0.1 + 0.2),
            Value::Real(1e300),
            Value::Real(f64::INFINITY),
            Value::Text("O'Brien\n\"quote\"".into()),
            Value::Text("a\0b".into()),
            Value::Blob(vec![0, 255, 16]),
        ] {
            let sql = format!("SELECT {}", value_literal(&value));
            let result: Value = connection.query_row(&sql, [], |row| row.get(0)).unwrap();
            assert_eq!(result, value, "{sql}");
        }
    }

    #[test]
    fn previews_are_short_and_single_line() {
        let preview = Cell::Text("a\nb".repeat(200)).preview();
        assert_eq!(preview.chars().count(), PREVIEW_CHARS + 1);
        assert!(!preview.contains('\n') && preview.ends_with('…'));
    }

    #[test]
    fn reads_back_what_quote_returns() {
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        for value in [
            Value::Null,
            Value::Integer(9_007_199_254_740_993),
            Value::Integer(i64::MIN),
            Value::Real(3.0),
            Value::Real(0.1),
            Value::Real(-1.5e300),
            Value::Real(f64::INFINITY),
            Value::Text("it's 'quoted'".into()),
            Value::Text("'".into()),
            Value::Text("123".into()),
            Value::Text(String::new()),
            Value::Blob(vec![0, 255, 16]),
            Value::Blob(vec![]),
        ] {
            let literal: String = connection
                .query_row("SELECT quote(?)", [&value], |row| row.get(0))
                .unwrap();
            assert_eq!(parse_literal(&literal), Some(value), "{literal}");
        }
        assert_eq!(parse_literal("oops"), None);
    }

    #[test]
    fn formats_numbers_for_people() {
        assert_eq!(format_count(7), "7");
        assert_eq!(format_count(1234567), "1,234,567");
        assert_eq!(format_bytes(12), "12 B");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_real(3.0), "3.0");

        i18n::set_current(i18n::Language::Indonesian);
        assert_eq!(format_count(1234567), "1.234.567");
        assert_eq!(format_bytes(1536), "1,5 KB");
        // SQL never follows the language.
        assert_eq!(format_real(1.5), "1.5");
        i18n::set_current(i18n::Language::English);
    }
}
