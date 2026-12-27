//! Reads CSV files into a table.

use std::{
    collections::HashSet,
    fs::File,
    io::Read as _,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, anyhow, ensure};
use csv::{Reader, ReaderBuilder, StringRecord};
use rusqlite::{
    Connection, params_from_iter,
    types::{Value, ValueRef},
};

use super::{
    Session,
    alter::{Change, NewColumn},
    d1::Client,
    value::{quote_identifier, sql_literal},
};
use crate::i18n::{tr, tr_count};

/// The characters that can separate two cells.
pub const DELIMITERS: [u8; 4] = *b",;\t|";
/// The rows shown before importing.
const SAMPLE_ROWS: usize = 3;

/// How to read a file.
#[derive(Clone, Debug, PartialEq)]
pub struct CsvFile {
    pub path: PathBuf,
    pub delimiter: u8,
    /// Whether the first row holds the names of the columns.
    pub header: bool,
}

/// What a file holds.
#[derive(Debug, PartialEq)]
pub struct Contents {
    pub file: CsvFile,
    /// The names and the types that fit every row.
    pub columns: Vec<NewColumn>,
    pub sample: Vec<Vec<String>>,
    pub rows: u64,
}

impl CsvFile {
    /// Guesses the delimiter and whether there is a header.
    pub fn detect(path: &Path) -> Result<Self> {
        let mut start = Vec::new();
        File::open(path)?.take(64 * 1024).read_to_end(&mut start)?;
        let records = |delimiter| -> Vec<csv::ByteRecord> {
            let reader = builder(delimiter).from_reader(&start[..]);
            let records = reader.into_byte_records();
            records.map_while(Result::ok).take(20).collect()
        };
        // The right one splits every row into the same number of cells.
        let score = |delimiter: &u8| {
            let records = records(*delimiter);
            let cells = records.first().map_or(0, csv::ByteRecord::len);
            let same = records.iter().filter(|record| record.len() == cells);
            match cells {
                0 | 1 => (0, 0),
                cells => (same.count() * 100 / records.len(), cells),
            }
        };
        let best = DELIMITERS
            .iter()
            .rev()
            .max_by_key(|delimiter| score(delimiter));
        let delimiter = *best.filter(|best| score(best).1 > 1).unwrap_or(&b',');
        let header = records(delimiter).first().is_some_and(|record| {
            let mut seen = HashSet::new();
            record.iter().all(|cell| {
                let cell = String::from_utf8_lossy(cell).trim().to_lowercase();
                !cell.is_empty() && !is_real(&cell) && seen.insert(cell)
            })
        });
        Ok(Self {
            path: path.into(),
            delimiter,
            header,
        })
    }

    /// Reads the whole file once.
    pub fn read(self) -> Result<Contents> {
        let mut rows = Rows::open(&self)?;
        let mut names = rows.header.clone().unwrap_or_default();
        let mut columns: Vec<Kind> = Vec::new();
        let mut sample = Vec::new();
        let mut count = 0;
        while let Some(record) = rows.next()? {
            // Rows can be shorter than others, and end with empty cells.
            let cells = record.iter().enumerate();
            let filled = cells.filter(|(_, cell)| !cell.is_empty()).last();
            let filled = filled.map_or(0, |(last, _)| last + 1);
            if filled > columns.len() {
                columns.resize_with(filled, Kind::default);
            }
            for (kind, cell) in columns.iter_mut().zip(record) {
                kind.add(cell);
            }
            if sample.len() < SAMPLE_ROWS {
                sample.push(record.iter().map(str::to_owned).collect());
            }
            count += 1;
        }
        let width = names.len().max(columns.len());
        ensure!(width > 0, tr!("import.empty"));
        names.resize(width, String::new());
        columns.resize_with(width, Kind::default);
        let names = unique_names(names);
        let columns = names.into_iter().zip(columns);
        Ok(Contents {
            file: self,
            columns: columns
                .map(|(name, kind)| NewColumn::new(name, kind.name()))
                .collect(),
            sample,
            rows: count,
        })
    }
}

fn builder(delimiter: u8) -> ReaderBuilder {
    let mut builder = ReaderBuilder::new();
    builder
        .has_headers(false)
        .flexible(true)
        .delimiter(delimiter);
    builder
}

struct Rows {
    reader: Reader<File>,
    record: StringRecord,
    header: Option<Vec<String>>,
}

impl Rows {
    fn open(file: &CsvFile) -> Result<Self> {
        let mut this = Self {
            reader: builder(file.delimiter).from_path(&file.path)?,
            record: StringRecord::new(),
            header: None,
        };
        if file.header {
            let header = this.next()?.context(tr!("import.empty"))?;
            this.header = Some(header.iter().map(str::to_owned).collect());
        }
        Ok(this)
    }

    fn next(&mut self) -> Result<Option<&StringRecord>> {
        let more = self.reader.read_record(&mut self.record);
        let more = more.map_err(|error| match error.kind() {
            csv::ErrorKind::Utf8 { pos, .. } => {
                let line = pos.as_ref().map_or(1, csv::Position::line);
                anyhow!(tr!("import.not_utf8", line = line))
            }
            _ => error.into(),
        })?;
        Ok(more.then_some(&self.record))
    }

    fn line(&self) -> u64 {
        self.record.position().map_or(0, csv::Position::line)
    }
}

/// The types that every cell of a column could have.
struct Kind {
    integer: bool,
    real: bool,
    filled: bool,
}

impl Default for Kind {
    fn default() -> Self {
        Self {
            integer: true,
            real: true,
            filled: false,
        }
    }
}

impl Kind {
    fn add(&mut self, cell: &str) {
        if !cell.is_empty() {
            self.filled = true;
            self.integer = self.integer && is_integer(cell);
            self.real = self.real && is_real(cell);
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Kind { filled: false, .. } => "TEXT",
            Kind { integer: true, .. } => "INTEGER",
            Kind { real: true, .. } => "REAL",
            _ => "TEXT",
        }
    }
}

/// Whether nothing is lost when this is stored as a number. `007` is not, because
/// it is more likely a code than a number.
fn is_integer(text: &str) -> bool {
    let number = text.parse::<i64>();
    number.is_ok_and(|number| number.to_string() == text)
}

fn is_real(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    let whole = digits.split(['.', 'e', 'E']).next().unwrap_or_default();
    let is_plain = whole == "0" || !whole.is_empty() && !whole.starts_with('0');
    // A floating point number keeps 15 digits.
    let count = digits.chars().filter(char::is_ascii_digit).count();
    is_plain
        && count <= 15
        && digits.starts_with(|ch: char| ch.is_ascii_digit())
        && text.parse::<f64>().is_ok_and(f64::is_finite)
}

/// Names that SQLite accepts in one table: not empty, and different without regard
/// to case.
fn unique_names(names: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    names
        .into_iter()
        .enumerate()
        .map(|(ix, name)| {
            let base = match name.trim() {
                "" => format!("column_{}", ix + 1),
                name => name.to_owned(),
            };
            let mut name = base.clone();
            let mut number = 2;
            while !seen.insert(name.to_lowercase()) {
                name = format!("{base}_{number}");
                number += 1;
            }
            name
        })
        .collect()
}

#[derive(Clone, Debug)]
pub struct Import {
    pub file: CsvFile,
    pub table: String,
    /// Creates the table with these columns first.
    pub create: Option<Vec<NewColumn>>,
    /// The column for each cell of a row. `None` leaves the cell out.
    pub targets: Vec<Option<String>>,
    /// Otherwise empty cells become empty text.
    pub empty_as_null: bool,
}

impl Import {
    /// Returns the number of rows added.
    ///
    /// A file gets all rows or none. D1 has no transactions over several requests,
    /// so there an error says how many rows were added before it.
    pub fn run(&self, session: &mut Session) -> Result<u64> {
        let mut chosen = HashSet::new();
        for column in self.targets.iter().flatten() {
            let is_new = chosen.insert(column.to_lowercase());
            ensure!(is_new, tr!("import.column_twice", name = column));
        }
        ensure!(!chosen.is_empty(), tr!("import.no_columns"));
        match session {
            Session::File(connection) => self.to_file(connection),
            Session::D1(client) => self.to_d1(client),
        }
    }

    fn create(&self) -> Result<Option<String>> {
        let change = self.create.clone().map(|columns| Change::CreateTable {
            table: self.table.clone(),
            columns,
        });
        change
            .map(|change| change.check().map(|()| change.sql()))
            .transpose()
    }

    /// The start of the INSERT, up to the values.
    fn insert(&self) -> String {
        let columns: Vec<_> = self.targets.iter().flatten().collect();
        let columns: Vec<_> = columns.iter().map(|name| quote_identifier(name)).collect();
        let table = quote_identifier(self.table.trim());
        format!("INSERT INTO {table} ({}) VALUES ", columns.join(", "))
    }

    /// Everything goes in as text; SQLite turns it into the type of the column.
    fn cells<'a>(&self, record: &'a StringRecord) -> impl Iterator<Item = Option<&'a str>> {
        let targets = self.targets.iter().enumerate();
        targets
            .filter(|(_, target)| target.is_some())
            .map(|(ix, _)| {
                let cell = record.get(ix);
                cell.filter(|cell| !cell.is_empty() || !self.empty_as_null)
            })
    }

    fn to_file(&self, connection: &mut Connection) -> Result<u64> {
        let transaction = connection.transaction()?;
        if let Some(sql) = self.create()? {
            transaction.execute_batch(&sql)?;
        }
        let places = vec!["?"; self.targets.iter().flatten().count()];
        let sql = format!("{}({})", self.insert(), places.join(", "));
        let mut statement = transaction.prepare(&sql)?;
        let mut rows = Rows::open(&self.file)?;
        let mut count = 0;
        while let Some(record) = rows.next()? {
            let added = statement.execute(params_from_iter(self.cells(record)));
            added.with_context(|| tr!("import.line", line = rows.line()))?;
            count += 1;
        }
        drop(statement);
        transaction.commit()?;
        Ok(count)
    }

    fn to_d1(&self, client: &Client) -> Result<u64> {
        /// D1 accepts statements of up to 100 KB.
        const MAX_STATEMENT: usize = 90_000;
        /// Each request has to finish within 30 seconds.
        const MAX_REQUEST: usize = 1_000_000;

        let head = self.insert();
        let mut request = Request::new(client);
        if let Some(sql) = self.create()? {
            request.add(sql, vec![], 0);
        }
        let mut statement = head.clone();
        let mut in_statement = 0;
        let mut rows = Rows::open(&self.file)?;
        while let Some(record) = rows.next().map_err(|error| request.explain(error))? {
            let literal = |cell: Option<&str>| match cell {
                Some(text) => sql_literal(ValueRef::Text(text.as_bytes())),
                None => "NULL".into(),
            };
            let values: Vec<_> = self.cells(record).map(literal).collect();
            let row = format!("({})", values.join(", "));
            if in_statement > 0 && statement.len() + row.len() > MAX_STATEMENT {
                request.add(std::mem::take(&mut statement), vec![], in_statement);
                statement.clone_from(&head);
                in_statement = 0;
            }
            if head.len() + row.len() > MAX_STATEMENT {
                // Only parameters can be longer than a statement.
                let mut texts = Vec::new();
                let place = |cell: Option<&str>| match cell {
                    Some(text) => {
                        texts.push(Value::Text(text.into()));
                        "?"
                    }
                    None => "NULL",
                };
                let values: Vec<_> = self.cells(record).map(place).collect();
                let sql = format!("{head}({})", values.join(", "));
                request.add(sql, texts, 1);
            } else {
                if in_statement > 0 {
                    statement.push_str(", ");
                }
                statement.push_str(&row);
                in_statement += 1;
            }
            if request.size > MAX_REQUEST {
                request.send()?;
            }
        }
        if in_statement > 0 {
            request.add(statement, vec![], in_statement);
        }
        request.send()?;
        Ok(request.done)
    }
}

/// Statements that go to D1 together. Either all of them take effect or none.
struct Request<'a> {
    client: &'a Client,
    statements: Vec<(String, Vec<Value>)>,
    size: usize,
    rows: u64,
    /// The rows of earlier requests.
    done: u64,
}

impl<'a> Request<'a> {
    fn new(client: &'a Client) -> Self {
        Self {
            client,
            statements: vec![],
            size: 0,
            rows: 0,
            done: 0,
        }
    }

    fn add(&mut self, sql: String, texts: Vec<Value>, rows: u64) {
        let length = |value: &Value| match value {
            Value::Text(text) => text.len(),
            _ => 0,
        };
        self.size += sql.len() + texts.iter().map(length).sum::<usize>();
        self.rows += rows;
        self.statements.push((sql, texts));
    }

    fn send(&mut self) -> Result<()> {
        let statements = std::mem::take(&mut self.statements);
        if statements.is_empty() {
            return Ok(());
        }
        let statements: Vec<_> = statements
            .iter()
            .map(|(sql, texts)| (&sql[..], texts.clone()))
            .collect();
        let sent = self.client.batch(&statements);
        sent.map_err(|error| self.explain(error))?;
        self.done += std::mem::take(&mut self.rows);
        self.size = 0;
        Ok(())
    }

    fn explain(&self, error: anyhow::Error) -> anyhow::Error {
        match self.done {
            0 => error,
            done => error.context(tr_count!("import.partial", done)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        super::{Database, d1::testing::FakeCloudflare, message, testing::TempDatabase},
        *,
    };

    fn contents(temp: &TempDatabase, text: impl AsRef<[u8]>) -> Result<Contents> {
        let path = temp.file("data.csv");
        std::fs::write(&path, text).unwrap();
        CsvFile::detect(&path)?.read()
    }

    fn import(contents: &Contents) -> Import {
        let names = contents
            .columns
            .iter()
            .map(|column| Some(column.name.clone()));
        Import {
            file: contents.file.clone(),
            table: "new".into(),
            create: Some(contents.columns.clone()),
            targets: names.collect(),
            empty_as_null: true,
        }
    }

    fn texts(session: &Session, sql: &str) -> Vec<String> {
        let rows = session.rows(sql, &[]).unwrap();
        rows.iter()
            .map(|row| super::super::value::value_literal(&row[0]))
            .collect()
    }

    #[test]
    fn detects_the_format() {
        let temp = TempDatabase::new("");
        for (text, delimiter, header) in [
            ("name,price\nTea,8000\n", b',', true),
            ("nama;harga\n\"Teh; manis\";8,5\nKopi;9,5", b';', true),
            ("a\tb\n1\t2", b'\t', true),
            ("a|b|c\n1|2|3", b'|', true),
            ("1,Tea\n2,Milk", b',', false),
            ("a,a\n1,2", b',', false),
            ("only one column\nx; y\nz", b',', true),
        ] {
            let file = contents(&temp, text).unwrap().file;
            assert_eq!((file.delimiter, file.header), (delimiter, header), "{text}");
        }
    }

    #[test]
    fn finds_names_and_types() {
        let temp = TempDatabase::new("");
        let text = "\u{feff}id,Price,code,big,Empty,id,\n\
                    1,2,007,9223372036854775807,,x\n\
                    -2,3.5,8,9223372036854775808,,,,extra,\n\n3\n";
        let path = temp.file("data.csv");
        std::fs::write(&path, text).unwrap();
        let file = CsvFile {
            path,
            delimiter: b',',
            header: true,
        };
        let contents = file.read().unwrap();
        let columns = contents.columns.iter();
        let columns: Vec<_> = columns
            .map(|it| format!("{} {}", it.name, it.kind))
            .collect();
        assert_eq!(
            columns,
            [
                "id INTEGER",
                "Price REAL",
                "code TEXT",
                "big TEXT",
                "Empty TEXT",
                "id_2 TEXT",
                "column_7 TEXT",
                "column_8 TEXT"
            ]
        );
        assert_eq!((contents.rows, contents.sample.len()), (3, 3));

        for text in [
            "1.",
            "+1",
            "1e999",
            "inf",
            "nan",
            "01.5",
            ".5",
            " 1",
            "1234567890.1234567",
        ] {
            assert!(
                !is_integer(text) && (!is_real(text) || text == "1."),
                "{text}"
            );
        }
    }

    #[test]
    fn explains_unreadable_files() {
        let temp = TempDatabase::new("");
        assert!(contents(&temp, "").is_err());
        let error = contents(&temp, b"a,b\n1,2\ncaf\xe9,3").unwrap_err();
        assert!(message(&error).contains("line 3"), "{error}");
        // Excel's "Unicode text".
        assert!(contents(&temp, b"\xff\xfea\0,\0b\0").is_err());
    }

    #[test]
    fn imports_into_a_new_and_an_existing_table() {
        let setup = "CREATE TABLE old(id INTEGER PRIMARY KEY, name TEXT DEFAULT 'x', n REAL)";
        let temp = TempDatabase::new(setup);
        let _server = FakeCloudflare::start(setup);
        let contents =
            contents(&temp, "n,name,skip\n1,it's?,a\n,,b\n2.5,\"two\nlines\",c").unwrap();
        let remote = Database::d1(FakeCloudflare::remote()).with_read_only(false);
        for mut session in [temp.database.connect().unwrap(), remote.connect().unwrap()] {
            assert_eq!(import(&contents).run(&mut session).unwrap(), 3);
            let types = "SELECT typeof(n) || typeof(name) FROM new";
            assert_eq!(
                texts(&session, types),
                ["'realtext'", "'nullnull'", "'realtext'"]
            );

            let existing = Import {
                table: "old".into(),
                create: None,
                targets: vec![Some("n".into()), Some("name".into()), None],
                empty_as_null: false,
                ..import(&contents)
            };
            assert_eq!(existing.run(&mut session).unwrap(), 3);
            let names = texts(&session, "SELECT id || name FROM old ORDER BY id");
            assert_eq!(names, ["'1it''s?'", "'2'", "'3two\nlines'"]);

            let twice = Import {
                targets: vec![Some("n".into()), Some("N".into())],
                ..existing
            };
            assert!(twice.run(&mut session).is_err());
        }
    }

    #[test]
    fn a_file_gets_all_rows_or_none() {
        let temp = TempDatabase::new("");
        let contents = contents(&temp, "id,name\n1,a\n2,b\n1,c").unwrap();
        let mut import = import(&contents);
        import.create.as_mut().unwrap()[0].primary_key = true;
        let mut session = temp.database.connect().unwrap();
        let error = message(&import.run(&mut session).unwrap_err());
        assert!(
            error.contains("line 4") && error.contains("UNIQUE"),
            "{error}"
        );
        assert!(session.rows("SELECT * FROM new", &[]).is_err());
    }

    #[test]
    fn splits_large_imports_for_d1() {
        let temp = TempDatabase::new("");
        let server = FakeCloudflare::start("");
        // More than one request, with one cell that does not fit in a statement.
        let mut text = String::from("id,text\n");
        for id in 0..2500 {
            text += &format!("{id},{}\n", "x".repeat(500));
        }
        text += &format!("2500,{}\n2501,end\n", "long".repeat(30_000));
        let contents = contents(&temp, &text).unwrap();
        let remote = Database::d1(FakeCloudflare::remote()).with_read_only(false);
        let mut session = remote.connect().unwrap();
        assert_eq!(import(&contents).run(&mut session).unwrap(), 2502);
        let check = "SELECT count(*) || ' ' || sum(id) || ' ' || max(length(text)) FROM new";
        assert_eq!(server.text(check), "2502 3128751 120000");

        // The second request fails, and the first cannot be undone.
        server.execute("CREATE TABLE new2(id INTEGER CHECK (id < 2400), text)");
        let failing = Import {
            table: "new2".into(),
            create: None,
            ..import(&contents)
        };
        let error = message(&failing.run(&mut session).unwrap_err());
        let added = server.text("SELECT count(*) || '' FROM new2");
        assert!(added != "0" && error.contains("rows"), "{error}");
    }
}
