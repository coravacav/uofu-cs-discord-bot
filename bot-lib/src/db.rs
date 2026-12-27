use color_eyre::eyre::{Result, bail};
use parking_lot::Mutex;
use rusqlite::Connection;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

/// Schema migrations, applied in order; `PRAGMA user_version` records how many
/// have run. Never edit a migration that has been deployed, append a new one.
const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/0001_initial.sql"),
    include_str!("../migrations/0002_yeet_time.sql"),
    include_str!("../migrations/0003_timeout_score.sql"),
];

const DEFAULT_DB_PATH: &str = "db/kingfisher.sqlite";

/// Handle to the bot's SQLite database.
///
/// Cloning is cheap (`Arc`) and tests can construct isolated instances with
/// [`Database::open_in_memory`].
#[derive(Clone)]
pub struct Database {
    conn: Arc<Mutex<Connection>>,
    is_file_backed: bool,
}

impl Database {
    /// Opens the configured database (`KINGFISHER_DB_PATH` or `db/kingfisher.sqlite`),
    /// applies pragmas, and runs pending migrations.
    pub fn open_default() -> Result<Self> {
        let path = std::env::var_os("KINGFISHER_DB_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_DB_PATH));
        Self::open(&path)
    }

    /// Opens a file-backed SQLite database at `path` with WAL enabled.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }

        tracing::info!(path = %path.display(), "opening SQLite database");
        let mut conn = Connection::open(path)?;
        configure_connection(&mut conn, true)?;

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            is_file_backed: true,
        })
    }

    /// Opens an isolated in-memory SQLite database with all migrations applied.
    pub fn open_in_memory() -> Result<Self> {
        let mut conn = Connection::open_in_memory()?;
        configure_connection(&mut conn, false)?;

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            is_file_backed: false,
        })
    }

    /// Runs `f` with exclusive access to the database on Tokio's blocking thread pool.
    pub(crate) async fn with<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let conn = Arc::clone(&self.conn);
        tokio::task::spawn_blocking(move || f(&mut conn.lock())).await?
    }

    /// Runs `f` synchronously against the database (intended for startup/shutdown).
    pub(crate) fn with_sync<T>(&self, f: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        f(&mut self.conn.lock())
    }

    /// Checkpoints the WAL cleanly during graceful shutdown so the main database file is up to date.
    pub fn checkpoint_truncate(&self) {
        if !self.is_file_backed {
            return;
        }

        let conn = self.conn.lock();
        if let Err(error) = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);") {
            tracing::warn!(?error, "Failed to checkpoint SQLite WAL on shutdown");
        }
    }
}

fn configure_connection(conn: &mut Connection, file_backed: bool) -> Result<()> {
    conn.pragma_update(None, "foreign_keys", true)?;
    conn.busy_timeout(Duration::from_secs(5))?;
    if file_backed {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
    }
    migrate(conn)?;
    Ok(())
}

fn migrate(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    let version: usize = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;

    let Some(pending) = MIGRATIONS.get(version..) else {
        bail!(
            "database schema version {version} is newer than this build supports ({})",
            MIGRATIONS.len()
        );
    };

    for migration in pending {
        tx.execute_batch(migration)?;
    }
    tx.pragma_update(None, "user_version", MIGRATIONS.len())?;
    tx.commit()?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Database, MIGRATIONS, migrate};
    use rusqlite::Connection;

    #[test]
    fn migrating_an_initial_database_keeps_yeet_scores_and_adds_yeet_times() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(MIGRATIONS[0]).unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
        conn.execute("INSERT INTO yeet_score (user_id, count) VALUES (1, 7)", [])
            .unwrap();

        migrate(&mut conn).unwrap();

        let (count, times): (u64, u64) = conn
            .query_row(
                "SELECT count, (SELECT COUNT(*) FROM yeet_time) FROM yeet_score WHERE user_id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!((count, times), (7, 0));
    }

    #[test]
    fn file_backed_database_enables_wal_and_foreign_keys() {
        let dir = std::env::temp_dir().join(format!(
            "kingfisher-db-test-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let path = dir.join("test.sqlite");
        let db = Database::open(&path).unwrap();

        let (journal_mode, foreign_keys): (String, i64) = db
            .with_sync(|conn| {
                let journal_mode: String =
                    conn.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
                let foreign_keys: i64 =
                    conn.pragma_query_value(None, "foreign_keys", |row| row.get(0))?;
                Ok((journal_mode, foreign_keys))
            })
            .unwrap();

        assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
        assert_eq!(foreign_keys, 1);

        db.checkpoint_truncate();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
