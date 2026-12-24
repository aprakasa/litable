//! The database layer. There is no UI code here, so everything can be tested
//! without opening a window.

pub mod edit;
pub mod export;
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
use rusqlite::{Connection, InterruptHandle, OpenFlags};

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

/// An open SQLite file.
///
/// SQLite connections are cheap, so every operation opens its own. That way a
/// slow query in one tab never holds up another tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Database {
    path: PathBuf,
    read_only: bool,
}

impl Database {
    /// Opens an existing file and checks that it really is SQLite.
    pub fn open(path: impl Into<PathBuf>, read_only: bool) -> Result<Self> {
        let path = path.into();
        if !path.is_file() {
            bail!(tr!("error.file_not_found", path = path.display()));
        }
        let path = std::path::absolute(&path).unwrap_or(path);
        let database = Self { path, read_only };
        database
            .reader()?
            .query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))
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

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn name(&self) -> String {
        self.path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.display().to_string())
    }

    pub fn read_only(&self) -> bool {
        self.read_only
    }

    pub fn with_read_only(&self, read_only: bool) -> Self {
        Self {
            path: self.path.clone(),
            read_only,
        }
    }

    /// A connection that follows this database's mode.
    pub fn connect(&self) -> Result<Connection> {
        let access = if self.read_only {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        } else {
            OpenFlags::SQLITE_OPEN_READ_WRITE
        };
        let connection =
            Connection::open_with_flags(&self.path, access | OpenFlags::SQLITE_OPEN_NO_MUTEX)
                .with_context(|| tr!("error.cannot_open", path = self.path.display()))?;
        connection.busy_timeout(BUSY_TIMEOUT)?;
        connection.pragma_update(None, "foreign_keys", true)?;
        Ok(connection)
    }

    /// A connection that is guaranteed not to change the database.
    pub fn reader(&self) -> Result<Connection> {
        let connection = self.connect()?;
        connection.pragma_update(None, "query_only", true)?;
        Ok(connection)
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
    /// Ties the token to a connection. Fails if it was already cancelled.
    pub fn attach(&self, connection: &Connection) -> Result<()> {
        let mut state = self.0.lock().unwrap();
        if state.cancelled {
            bail!(tr!("error.cancelled"));
        }
        state.handle = Some(connection.get_interrupt_handle());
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
            database.connect().unwrap().execute_batch(sql).unwrap();
            Self {
                database,
                directory,
            }
        }

        pub fn file(&self, name: &str) -> PathBuf {
            self.directory.join(name)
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
    use super::{testing::TempDatabase, *};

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
        assert!(Database::create(temp.database.path()).is_err());
        let count: i64 = temp
            .database
            .reader()
            .unwrap()
            .query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn readers_and_read_only_databases_cannot_write() {
        let temp = TempDatabase::new("CREATE TABLE a(x)");
        let insert = "INSERT INTO a VALUES (1)";
        assert!(temp.database.reader().unwrap().execute(insert, []).is_err());
        let locked = temp.database.with_read_only(true);
        assert!(locked.connect().unwrap().execute(insert, []).is_err());
        assert!(temp.database.connect().unwrap().execute(insert, []).is_ok());
    }

    #[test]
    fn a_cancelled_token_refuses_new_work() {
        let temp = TempDatabase::new("");
        let token = CancelToken::default();
        token.cancel();
        assert!(token.attach(&temp.database.reader().unwrap()).is_err());
    }
}
