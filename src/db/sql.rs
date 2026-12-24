//! A small SQL scanner that finds statement boundaries and risky statements.

use crate::i18n::tr;
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Token<'a> {
    Word(&'a str),
    Semicolon,
    /// A literal, quoted identifier, number or other punctuation.
    Other,
}

/// Splits SQL into tokens, skipping whitespace and comments.
fn tokens(sql: &str) -> impl Iterator<Item = (Range<usize>, Token<'_>)> {
    let bytes = sql.as_bytes();
    let mut position = 0;
    std::iter::from_fn(move || {
        loop {
            let start = position;
            let first = *bytes.get(start)?;
            let rest = &sql[start..];
            if first.is_ascii_whitespace() {
                position += 1;
                continue;
            }
            if rest.starts_with("--") {
                position += rest.find('\n').map_or(rest.len(), |end| end + 1);
                continue;
            }
            if let Some(comment) = rest.strip_prefix("/*") {
                position += comment.find("*/").map_or(rest.len(), |end| end + 4);
                continue;
            }
            let token = match first {
                b';' => {
                    position += 1;
                    Token::Semicolon
                }
                b'\'' | b'"' | b'`' => {
                    position += 1;
                    // A doubled quote inside a literal is an escaped quote.
                    while let Some(&byte) = bytes.get(position) {
                        position += 1;
                        if byte == first {
                            if bytes.get(position) != Some(&first) {
                                break;
                            }
                            position += 1;
                        }
                    }
                    Token::Other
                }
                b'[' => {
                    position += rest.find(']').map_or(rest.len(), |end| end + 1);
                    Token::Other
                }
                _ if is_word(first) => {
                    while bytes.get(position).is_some_and(|byte| is_word(*byte)) {
                        position += 1;
                    }
                    Token::Word(&sql[start..position])
                }
                _ => {
                    position += 1;
                    Token::Other
                }
            };
            return Some((start..position, token));
        }
    })
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$' || !byte.is_ascii()
}

/// The byte range of each statement, without its semicolon or outer whitespace.
pub fn statements(sql: &str) -> Vec<Range<usize>> {
    let mut statements = Vec::new();
    let mut current: Option<Range<usize>> = None;
    let mut words: Vec<String> = Vec::new();
    let mut is_trigger = false;
    // A trigger body has its own semicolons and only ends at `; END ;`.
    let mut end_after_semicolon = false;
    let mut previous_semicolon = false;

    for (range, token) in tokens(sql) {
        if token == Token::Semicolon && (!is_trigger || end_after_semicolon) {
            statements.extend(current.take());
            words.clear();
            is_trigger = false;
            end_after_semicolon = false;
            previous_semicolon = false;
            continue;
        }
        end_after_semicolon = previous_semicolon
            && matches!(token, Token::Word(word) if word.eq_ignore_ascii_case("end"));
        previous_semicolon = token == Token::Semicolon;
        if words.len() < 3 {
            words.push(match token {
                Token::Word(word) => word.to_ascii_uppercase(),
                _ => String::new(),
            });
            let words: Vec<_> = words.iter().map(String::as_str).collect();
            is_trigger |= matches!(
                words[..],
                ["CREATE", "TRIGGER", ..] | ["CREATE", "TEMP" | "TEMPORARY", "TRIGGER"]
            );
        }
        match &mut current {
            Some(current) => current.end = range.end,
            None => current = Some(range),
        }
    }
    statements.extend(current);
    statements
}

/// The statement under the cursor, or the last one before it.
pub fn statement_at(sql: &str, offset: usize) -> Option<Range<usize>> {
    let statements = statements(sql);
    statements
        .iter()
        .find(|range| offset <= range.end)
        .filter(|range| {
            // A cursor on the blank line after a statement still
            // counts as pointing at that statement.
            range.start <= offset || !statements.iter().any(|other| other.end < offset)
        })
        .or_else(|| statements.iter().rev().find(|range| range.end < offset))
        .cloned()
}

/// Why a statement needs confirmation before it runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Risk {
    DropObject,
    DeleteAll,
    UpdateAll,
    DropColumn,
}

impl Risk {
    pub fn description(self) -> String {
        match self {
            Risk::DropObject => tr!("risk.drop_object"),
            Risk::DeleteAll => tr!("risk.delete_all"),
            Risk::UpdateAll => tr!("risk.update_all"),
            Risk::DropColumn => tr!("risk.drop_column"),
        }
    }
}

/// `None` when the statement can run without asking.
pub fn risk(statement: &str) -> Option<Risk> {
    let words: Vec<String> = tokens(statement)
        .filter_map(|(_, token)| match token {
            Token::Word(word) => Some(word.to_ascii_uppercase()),
            _ => None,
        })
        .collect();
    let has = |word: &str| words.iter().any(|other| other == word);
    // After WITH, the main command only comes after the CTEs.
    let command = match words.first()?.as_str() {
        "WITH" => words
            .iter()
            .map(String::as_str)
            .find(|word| matches!(*word, "DELETE" | "UPDATE"))?,
        "EXPLAIN" => return None,
        command => command,
    };
    match command {
        "DROP" => Some(Risk::DropObject),
        "DELETE" if !has("WHERE") => Some(Risk::DeleteAll),
        "UPDATE" if !has("WHERE") => Some(Risk::UpdateAll),
        "ALTER" if has("DROP") => Some(Risk::DropColumn),
        _ => None,
    }
}

/// PRAGMA commands that only look something up.
const READING_PRAGMAS: [&str; 9] = [
    "FOREIGN_KEY_CHECK",
    "FOREIGN_KEY_LIST",
    "INDEX_INFO",
    "INDEX_LIST",
    "INDEX_XINFO",
    "QUICK_CHECK",
    "TABLE_INFO",
    "TABLE_LIST",
    "TABLE_XINFO",
];

/// Whether this is a single statement that certainly does not write.
///
/// SQLite itself answers this for files. D1 has no such check, so anything this
/// scanner is not sure about counts as writing.
pub fn only_reads(sql: &str) -> bool {
    // SQLite reads `$name(…)` as one variable, whatever is between the
    // parentheses, and skips a byte order mark. This scanner does neither, so
    // both could hide a statement from it.
    let misread =
        |(range, _): (Range<usize>, _)| sql[range].starts_with(['$', '@', '#', ':', '\u{feff}']);
    if statements(sql).len() != 1 || tokens(sql).any(misread) {
        return false;
    }
    let mut depth = 0;
    // The words outside parentheses. CTEs are inside them and can only read.
    let words: Vec<String> = tokens(sql)
        .filter_map(|(range, token)| {
            match &sql[range] {
                "(" => depth += 1,
                ")" => depth -= 1,
                _ => {}
            }
            match token {
                Token::Word(word) if depth == 0 => Some(word.to_ascii_uppercase()),
                _ => None,
            }
        })
        .collect();
    let mut words = words.iter().map(String::as_str);
    match words.next() {
        Some("SELECT" | "VALUES") => true,
        Some("WITH") => words
            .find(|word| {
                matches!(
                    *word,
                    "SELECT" | "VALUES" | "INSERT" | "REPLACE" | "UPDATE" | "DELETE"
                )
            })
            .is_some_and(|word| matches!(word, "SELECT" | "VALUES")),
        // EXPLAIN runs nothing, except that some PRAGMAs act while being prepared.
        Some("EXPLAIN") => words.all(|word| word != "PRAGMA"),
        Some("PRAGMA") => {
            words
                .next()
                .is_some_and(|name| READING_PRAGMAS.contains(&name))
                && !tokens(sql).any(|(range, _)| &sql[range] == "=")
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(sql: &str) -> Vec<&str> {
        statements(sql)
            .into_iter()
            .map(|range| &sql[range])
            .collect()
    }

    #[test]
    fn splits_around_strings_and_comments() {
        assert_eq!(
            split("SELECT ';' ; -- a;b\nSELECT \"x;\", [y;], 'it''s;' /* ; */; ;"),
            ["SELECT ';'", "SELECT \"x;\", [y;], 'it''s;'"]
        );
        assert!(split(" -- only a comment\n ;; ").is_empty());
        assert_eq!(
            split("SELECT 'é;ü'; SELECT 2"),
            ["SELECT 'é;ü'", "SELECT 2"]
        );
        assert_eq!(split("SELECT 'not finished; "), ["SELECT 'not finished; "]);
        assert_eq!(split("SELECT 1 /* open"), ["SELECT 1"]);
    }

    #[test]
    fn keeps_trigger_bodies_together() {
        let trigger = "CREATE TEMP TRIGGER t AFTER INSERT ON a BEGIN
            SELECT CASE WHEN 1 THEN 2 END; UPDATE a SET x = 1; END";
        let sql = format!("{trigger};\nSELECT 1;");
        assert_eq!(split(&sql), [trigger, "SELECT 1"]);
        assert_eq!(split("CREATE TABLE trigger_log(x); SELECT 1").len(), 2);
    }

    #[test]
    fn finds_the_statement_under_the_cursor() {
        let sql = "SELECT 1;\n\nSELECT 2;\n";
        let at = |offset| statement_at(sql, offset).map(|range| &sql[range]);
        assert_eq!(at(0), Some("SELECT 1"));
        assert_eq!(at(9), Some("SELECT 1"));
        assert_eq!(at(10), Some("SELECT 1"));
        assert_eq!(at(11), Some("SELECT 2"));
        assert_eq!(at(sql.len()), Some("SELECT 2"));
        assert_eq!(statement_at("  SELECT 3", 0), Some(2..10));
        assert_eq!(statement_at("", 0), None);
    }

    #[test]
    fn flags_destructive_statements() {
        for (sql, expected) in [
            ("drop table a", Risk::DropObject),
            ("DELETE FROM a", Risk::DeleteAll),
            ("UPDATE a SET x = 'WHERE'", Risk::UpdateAll),
            ("WITH c AS (SELECT 1) DELETE FROM a", Risk::DeleteAll),
            ("ALTER TABLE a DROP COLUMN b", Risk::DropColumn),
        ] {
            assert_eq!(risk(sql), Some(expected), "{sql}");
        }
        for sql in [
            "SELECT 1",
            "DELETE FROM a WHERE id = 1",
            "UPDATE a SET x = 1 WHERE id = 2",
            "WITH c AS (SELECT 1) SELECT * FROM c",
            "EXPLAIN DROP TABLE a",
            "ALTER TABLE a ADD COLUMN b",
        ] {
            assert!(risk(sql).is_none(), "{sql}");
        }
    }

    #[test]
    fn recognizes_statements_that_only_read() {
        for sql in [
            "SELECT 1",
            " -- note\n select replace(a, 'x', 'y') FROM t; ",
            "VALUES (1), (2)",
            "WITH a AS (SELECT 1), b(x) AS (SELECT 2) SELECT * FROM a, b",
            "EXPLAIN QUERY PLAN DELETE FROM a",
            "PRAGMA table_info(\"delete\")",
            "SELECT ';DROP TABLE a'",
            "SELECT data ->> '$.a:b', price$ FROM a",
        ] {
            assert!(only_reads(sql), "{sql}");
        }
        for sql in [
            "",
            "DELETE FROM a",
            "WITH x AS (SELECT 1) DELETE FROM a WHERE id = 1",
            "WITH x AS (SELECT 1) INSERT INTO a SELECT * FROM x",
            "WITH x AS (SELECT 1) REPLACE INTO a SELECT * FROM x",
            "SELECT 1; DELETE FROM a",
            "SELECT * FROM a WHERE (1\n) ; DELETE FROM a; --\n)",
            "PRAGMA user_version = 5",
            "PRAGMA optimize",
            "EXPLAIN PRAGMA user_version = 5",
            "VACUUM",
            "CREATE TABLE a(x)",
            "(DELETE FROM a)",
            "SELECT $a('); DELETE FROM a; --')",
            "SELECT @a('); DELETE FROM a; --')",
            "SELECT :a('); DELETE FROM a; --')",
            "WITH x AS (SELECT 1) \u{feff}INSERT INTO a SELECT * FROM x",
        ] {
            assert!(!only_reads(sql), "{sql}");
        }
    }
}
