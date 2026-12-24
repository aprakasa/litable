//! Completion for the SQL editor: tables, columns and keywords.

use std::{cell::RefCell, rc::Rc};

use gpui_kit::{
    App, Result, Task, Window,
    component::{
        RopeExt as _,
        input::{CompletionProvider, Rope},
    },
};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    TextEdit,
};

use crate::db::{schema::Schema, value::quote_identifier};

const MAX_ITEMS: usize = 50;

const KEYWORDS: &[&str] = &[
    "ALTER TABLE",
    "AND",
    "AS",
    "ASC",
    "BEGIN",
    "BETWEEN",
    "CASE",
    "CAST",
    "COMMIT",
    "COUNT",
    "CREATE INDEX",
    "CREATE TABLE",
    "CREATE VIEW",
    "DEFAULT",
    "DELETE FROM",
    "DESC",
    "DISTINCT",
    "DROP TABLE",
    "ELSE",
    "END",
    "EXISTS",
    "EXPLAIN QUERY PLAN",
    "FOREIGN KEY",
    "FROM",
    "GROUP BY",
    "HAVING",
    "IN",
    "INNER JOIN",
    "INSERT INTO",
    "IS NOT NULL",
    "IS NULL",
    "JOIN",
    "LEFT JOIN",
    "LIKE",
    "LIMIT",
    "NOT",
    "NULL",
    "OFFSET",
    "ON",
    "OR",
    "ORDER BY",
    "PRAGMA",
    "PRIMARY KEY",
    "REFERENCES",
    "RETURNING",
    "ROLLBACK",
    "SELECT",
    "SET",
    "SUM",
    "THEN",
    "UNION ALL",
    "UNIQUE",
    "UPDATE",
    "VACUUM",
    "VALUES",
    "WHEN",
    "WHERE",
    "WITH",
];

/// The schema is shared with the workspace, so it is always up to date.
pub type SharedSchema = Rc<RefCell<Schema>>;

pub struct SqlCompletion {
    schema: SharedSchema,
}

impl SqlCompletion {
    pub fn new(schema: SharedSchema) -> Self {
        Self { schema }
    }
}

impl CompletionProvider for SqlCompletion {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _: CompletionContext,
        _: &mut Window,
        _: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let sql = text.to_string();
        let (start, suggestions) = suggest(&self.schema.borrow(), &sql, offset);
        let range = lsp_types::Range::new(
            text.offset_to_position(start),
            text.offset_to_position(offset),
        );
        let items = suggestions
            .into_iter()
            .map(|(label, insert, kind)| CompletionItem {
                label,
                kind: Some(kind),
                text_edit: Some(CompletionTextEdit::Edit(TextEdit::new(range, insert))),
                ..Default::default()
            })
            .collect();
        Task::ready(Ok(CompletionResponse::Array(items)))
    }

    fn is_completion_trigger(&self, _: usize, new_text: &str, _: &mut App) -> bool {
        let mut chars = new_text.chars();
        matches!((chars.next(), chars.next()), (Some(ch), None) if is_word(ch) || ch == '.')
    }
}

fn is_word(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

type Suggestion = (String, String, CompletionItemKind);

/// Where the word being typed starts, and the suggestions to replace it.
fn suggest(schema: &Schema, sql: &str, offset: usize) -> (usize, Vec<Suggestion>) {
    let before = &sql[..offset];
    let start = before
        .char_indices()
        .rev()
        .take_while(|(_, ch)| is_word(*ch))
        .last()
        .map_or(offset, |(ix, _)| ix);
    let word = before[start..].to_lowercase();
    let mut items: Vec<Suggestion> = Vec::new();

    if let Some(owner) = before[..start].strip_suffix('.') {
        let owner = trailing_name(owner);
        let table = resolve_table(schema, sql, &owner);
        for column in table
            .map(|(_, columns)| columns.as_slice())
            .unwrap_or_default()
        {
            if column.to_lowercase().starts_with(&word) {
                items.push((
                    column.clone(),
                    identifier(column),
                    CompletionItemKind::FIELD,
                ));
            }
        }
        return (start, items);
    }
    if word.is_empty() || word.starts_with(|ch: char| ch.is_ascii_digit()) {
        return (start, items);
    }

    for (table, _) in &schema.columns {
        if table.to_lowercase().starts_with(&word) {
            items.push((table.clone(), identifier(table), CompletionItemKind::CLASS));
        }
    }
    // Only columns of tables mentioned in this query.
    let names: Vec<_> = words(sql).map(str::to_lowercase).collect();
    for (table, columns) in &schema.columns {
        if !names.contains(&table.to_lowercase()) {
            continue;
        }
        for column in columns {
            if column.to_lowercase().starts_with(&word)
                && !items.iter().any(|(label, ..)| label == column)
            {
                items.push((
                    column.clone(),
                    identifier(column),
                    CompletionItemKind::FIELD,
                ));
            }
        }
    }
    for keyword in KEYWORDS {
        if keyword.to_lowercase().starts_with(&word) {
            items.push((
                keyword.to_string(),
                keyword.to_string(),
                CompletionItemKind::KEYWORD,
            ));
        }
    }
    items.truncate(MAX_ITEMS);
    // There is no point in suggesting a word that is already complete.
    if items.len() == 1 && items[0].1.to_lowercase() == word {
        items.clear();
    }
    (start, items)
}

fn words(sql: &str) -> impl Iterator<Item = &str> {
    sql.split(|ch: char| !is_word(ch))
        .filter(|word| !word.is_empty())
}

/// The name at the end of the text, quoted or not.
fn trailing_name(text: &str) -> String {
    if let Some(text) = text.strip_suffix('"') {
        return text.rsplit('"').next().unwrap_or_default().to_string();
    }
    let start = text
        .char_indices()
        .rev()
        .take_while(|(_, ch)| is_word(*ch))
        .last()
        .map_or(text.len(), |(ix, _)| ix);
    text[start..].to_string()
}

/// Finds a table by name or by an alias such as `FROM orders AS o`.
fn resolve_table<'a>(
    schema: &'a Schema,
    sql: &str,
    name: &str,
) -> Option<&'a (String, Vec<String>)> {
    let find = |name: &str| {
        schema
            .columns
            .iter()
            .find(|(table, _)| table.eq_ignore_ascii_case(name))
    };
    if let Some(table) = find(name) {
        return Some(table);
    }
    let words: Vec<_> = words(sql).collect();
    words.iter().enumerate().find_map(|(ix, word)| {
        if !word.eq_ignore_ascii_case(name) || ix == 0 {
            return None;
        }
        let previous = words[ix - 1];
        if previous.eq_ignore_ascii_case("as") && ix > 1 {
            find(words[ix - 2])
        } else {
            find(previous)
        }
    })
}

/// Names are only quoted when they need to be.
fn identifier(name: &str) -> String {
    let plain = !name.is_empty()
        && !name.starts_with(|ch: char| ch.is_ascii_digit())
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        && !KEYWORDS.iter().any(|keyword| {
            keyword
                .split(' ')
                .any(|keyword| keyword.eq_ignore_ascii_case(name))
        });
    if plain {
        name.to_string()
    } else {
        quote_identifier(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema() -> Schema {
        Schema {
            objects: vec![],
            columns: vec![
                ("purchases".into(), vec!["id".into(), "total price".into()]),
                ("publishers".into(), vec!["id".into(), "name".into()]),
            ],
        }
    }

    fn labels(sql: &str) -> Vec<String> {
        let (_, items) = suggest(&schema(), sql, sql.len());
        items.into_iter().map(|(label, ..)| label).collect()
    }

    #[test]
    fn suggests_tables_columns_and_keywords() {
        assert_eq!(labels("SELECT * FROM pu"), ["purchases", "publishers"]);
        assert_eq!(labels("SELECT * FROM publishers WHERE na"), ["name"]);
        assert_eq!(labels("sel"), ["SELECT"]);
        assert!(labels("SELECT ").is_empty());
        assert!(labels("SELECT 1").is_empty());
    }

    #[test]
    fn resolves_columns_after_a_dot() {
        assert_eq!(labels("SELECT publishers."), ["id", "name"]);
        let sql = "SELECT p. FROM purchases AS p JOIN publishers c";
        let (start, items) = suggest(&schema(), sql, 9);
        assert_eq!(start, 9);
        assert_eq!(items[1].1, "\"total price\"");
        assert_eq!(labels("SELECT * FROM publishers c WHERE c.n"), ["name"]);
        assert!(labels("SELECT x.").is_empty());
    }
}
