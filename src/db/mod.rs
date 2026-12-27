//! The database layer. There is no UI code here, so everything can be tested
//! without opening a window.

pub mod alter;
pub mod d1;
pub mod edit;
pub mod export;
pub mod import;
pub mod local_d1;
pub mod query;
pub mod schema;
pub mod sql;
pub mod value;

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use crate::i18n::tr;
use anyhow::{Context as _, Result, bail};
use rusqlite::{Connection, InterruptHandle, OpenFlags, params_from_iter, types::Value};

/// How long to wait for a database locked by another process.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// The error message to show.
///
/// `rusqlite` adds the whole SQL text and a generic error code to its message,
/// but that SQL is already on screen.
pub fn message(error: &anyhow::Error) -> String {
    let mut parts = Vec::new();
    for cause in error.chain() {
        match cause.downcast_ref::<rusqlite::Error>() {
            Some(rusqlite::Error::SqlInputError { msg, .. }) => {
                parts.push(msg.clone());
                break;
            }
            Some(rusqlite::Error::SqliteFailure(_, Some(text))) => {
                parts.push(text.clone());
                break;
            }
            _ => parts.push(cause.to_string()),
        }
    }
    parts.join(": ")
}

/// An open database: a SQLite file, or one in Cloudflare D1.
///
/// SQLite connections are cheap, so every operation opens its own. That way a
/// slow query in one tab never holds up another tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Database {
    place: Place,
    /// A better name than that of the file, for a local D1 database.
    label: Option<String>,
    read_only: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Place {
    File(PathBuf),
    D1(d1::Remote),
}

impl Database {
    /// Opens an existing file and checks that it really is SQLite.
    pub fn open(path: impl Into<PathBuf>, read_only: bool) -> Result<Self> {
        let path = path.into();
        if !path.is_file() {
            bail!(tr!("error.file_not_found", path = path.display()));
        }
        let path = std::path::absolute(&path).unwrap_or(path);
        let database = Self {
            place: Place::File(path),
            label: None,
            read_only,
        };
        database
            .reader()?
            .rows("SELECT count(*) FROM sqlite_schema", &[])
            .with_context(|| tr!("error.not_a_database", name = database.name()))?;
        Ok(database)
    }

    /// Creates an empty database. An existing file is never overwritten.
    pub fn create(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        std::fs::File::create_new(&path)
            .with_context(|| tr!("error.cannot_create", path = path.display()))?;
        // VACUUM writes the header, so the file is recognized as SQLite right away.
        Connection::open(&path)?.execute_batch("VACUUM")?;
        Self::open(path, false)
    }

    /// A D1 database. It starts read-only, because it is often in use elsewhere.
    pub fn d1(remote: d1::Remote) -> Self {
        Self {
            place: Place::D1(remote),
            label: None,
            read_only: true,
        }
    }

    pub fn with_label(self, label: Option<String>) -> Self {
        Self { label, ..self }
    }

    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    /// `None` when the database is not a file on this computer.
    pub fn path(&self) -> Option<&Path> {
        match &self.place {
            Place::File(path) => Some(path),
            Place::D1(_) => None,
        }
    }

    /// `None` when the database is a file on this computer.
    pub fn remote(&self) -> Option<&d1::Remote> {
        match &self.place {
            Place::File(_) => None,
            Place::D1(remote) => Some(remote),
        }
    }

    pub fn name(&self) -> String {
        if let Some(label) = &self.label {
            return label.clone();
        }
        match &self.place {
            Place::File(path) => path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string()),
            Place::D1(remote) => remote.address.name.clone(),
        }
    }

    /// Where the database is, for people to read.
    pub fn location(&self) -> String {
        match &self.place {
            Place::File(path) => path.display().to_string(),
            Place::D1(remote) => format!("Cloudflare D1 · {}", remote.address.name),
        }
    }

    pub fn read_only(&self) -> bool {
        self.read_only
    }

    pub fn with_read_only(&self, read_only: bool) -> Self {
        Self {
            place: self.place.clone(),
            label: self.label.clone(),
            read_only,
        }
    }

    /// A session that follows this database's mode.
    pub fn connect(&self) -> Result<Session> {
        let path = match &self.place {
            Place::File(path) => path,
            Place::D1(remote) => {
                let client = d1::Client::new(remote.clone(), !self.read_only);
                return Ok(Session::D1(client));
            }
        };
        let access = if self.read_only {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        } else {
            OpenFlags::SQLITE_OPEN_READ_WRITE
        };
        let connection =
            Connection::open_with_flags(path, access | OpenFlags::SQLITE_OPEN_NO_MUTEX)
                .with_context(|| tr!("error.cannot_open", path = path.display()))?;
        connection.busy_timeout(BUSY_TIMEOUT)?;
        connection.pragma_update(None, "foreign_keys", true)?;
        Ok(Session::File(connection))
    }

    /// A session that is guaranteed not to change the database.
    pub fn reader(&self) -> Result<Session> {
        let session = self.with_read_only(true).connect()?;
        if let Session::File(connection) = &session {
            connection.pragma_update(None, "query_only", true)?;
        }
        Ok(session)
    }
}

/// Something that runs SQL: a SQLite connection or the D1 API.
pub enum Session {
    File(Connection),
    D1(d1::Client),
}

impl Session {
    /// All rows of one query. Meant for small results, such as the schema.
    pub fn rows(&self, sql: &str, parameters: &[Value]) -> Result<Vec<Vec<Value>>> {
        match self {
            Session::File(connection) => {
                let mut statement = connection.prepare(sql)?;
                let columns = statement.column_count();
                Ok(statement
                    .query_map(params_from_iter(parameters), |row| {
                        (0..columns).map(|ix| row.get(ix)).collect()
                    })?
                    .collect::<rusqlite::Result<_>>()?)
            }
            Session::D1(client) => Ok(client.query(sql, parameters)?.rows),
        }
    }

    /// Several queries at once, which costs D1 only one trip over the network.
    pub fn batch(&self, queries: &[(&str, Vec<Value>)]) -> Result<Vec<Vec<Vec<Value>>>> {
        match self {
            Session::File(_) => queries
                .iter()
                .map(|(sql, parameters)| self.rows(sql, parameters))
                .collect(),
            Session::D1(client) => {
                let answers = client.batch(queries)?;
                Ok(answers.into_iter().map(|answer| answer.rows).collect())
            }
        }
    }

    pub fn in_transaction(&self) -> bool {
        match self {
            Session::File(connection) => !connection.is_autocommit(),
            Session::D1(_) => false,
        }
    }
}

/// Notices that a D1 database changed without reading, and paying for, any rows.
///
/// SQLite counts the changes made through a connection, and D1 sends every
/// client through the same one. Cloudflare does not promise this, and the count
/// starts again when the database moves, so this can miss a change. Read the
/// data now and then whatever the answer is.
pub struct ChangeWatch {
    count: i64,
    /// How much one look moves the count, as D1 may keep its own records.
    step: i64,
}

impl ChangeWatch {
    /// `None` when there is nothing to compare, as with a file.
    pub fn start(session: &Session) -> Option<Self> {
        let first = Self::count(session)?;
        let count = Self::count(session)?;
        Some(Self {
            count,
            step: count.wrapping_sub(first),
        })
    }

    /// Whether something changed since the last look.
    pub fn changed(&mut self, session: &Session) -> bool {
        let expected = self.count.wrapping_add(self.step);
        let Some(count) = Self::count(session) else {
            return true;
        };
        self.count = count;
        count != expected
    }

    fn count(session: &Session) -> Option<i64> {
        let Session::D1(client) = session else {
            return None;
        };
        let answer = client.query("SELECT total_changes()", &[]).ok()?;
        match answer.rows.first()?.first()? {
            Value::Integer(count) => Some(*count),
            _ => None,
        }
    }
}

/// Cancels database work running on another thread.
#[derive(Clone, Default)]
pub struct CancelToken(Arc<Mutex<CancelState>>);

#[derive(Default)]
struct CancelState {
    cancelled: bool,
    handle: Option<InterruptHandle>,
}

impl CancelToken {
    /// Ties the token to a session. Fails if it was already cancelled.
    pub fn attach(&self, session: &mut Session) -> Result<()> {
        let mut state = self.0.lock().unwrap();
        if state.cancelled {
            bail!(tr!("error.cancelled"));
        }
        match session {
            Session::File(connection) => state.handle = Some(connection.get_interrupt_handle()),
            Session::D1(client) => client.set_cancel(self.clone()),
        }
        Ok(())
    }

    pub fn cancel(&self) {
        let mut state = self.0.lock().unwrap();
        state.cancelled = true;
        if let Some(handle) = &state.handle {
            handle.interrupt();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.lock().unwrap().cancelled
    }
}

#[cfg(test)]
pub mod testing {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A temporary database file that is deleted on drop.
    pub struct TempDatabase {
        pub database: Database,
        directory: PathBuf,
    }

    impl TempDatabase {
        pub fn new(sql: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let directory = std::env::temp_dir().join(format!(
                "litable-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&directory).unwrap();
            let database = Database::create(directory.join("test.db")).unwrap();
            let temp = Self {
                database,
                directory,
            };
            temp.connection().execute_batch(sql).unwrap();
            temp
        }

        /// A plain connection, to prepare or check data.
        pub fn connection(&self) -> Connection {
            connection(self.database.connect())
        }

        pub fn path(&self) -> PathBuf {
            self.database.path().unwrap().to_path_buf()
        }

        pub fn file(&self, name: &str) -> PathBuf {
            self.directory.join(name)
        }
    }

    pub fn connection(session: Result<Session>) -> Connection {
        match session.unwrap() {
            Session::File(connection) => connection,
            Session::D1(_) => panic!("not a file"),
        }
    }

    impl Drop for TempDatabase {
        fn drop(&mut self) {
            _ = std::fs::remove_dir_all(&self.directory);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        testing::{TempDatabase, connection},
        *,
    };

    #[test]
    fn rejects_files_that_are_not_sqlite() {
        let temp = TempDatabase::new("");
        let path = temp.file("notes.txt");
        std::fs::write(&path, "clearly not a sqlite database, only ordinary text").unwrap();
        assert!(Database::open(&path, false).is_err());
        assert!(Database::open(temp.file("missing.db"), false).is_err());
    }

    #[test]
    fn create_never_overwrites() {
        let temp = TempDatabase::new("CREATE TABLE a(x)");
        assert!(Database::create(temp.path()).is_err());
        let count: i64 = temp
            .connection()
            .query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn readers_and_read_only_databases_cannot_write() {
        let temp = TempDatabase::new("CREATE TABLE a(x)");
        let insert = "INSERT INTO a VALUES (1)";
        assert!(
            connection(temp.database.reader())
                .execute(insert, [])
                .is_err()
        );
        let locked = temp.database.with_read_only(true);
        assert!(connection(locked.connect()).execute(insert, []).is_err());
        assert!(temp.connection().execute(insert, []).is_ok());
    }

    #[test]
    fn a_cancelled_token_refuses_new_work() {
        let temp = TempDatabase::new("");
        let token = CancelToken::default();
        token.cancel();
        assert!(token.attach(&mut temp.database.reader().unwrap()).is_err());
    }
}
