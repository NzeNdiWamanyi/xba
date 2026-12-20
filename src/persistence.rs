//! SQLite persistence — schema migrations for the PRD section 10 tables
//! (users, browser_sessions, tasks, task_events, providers, models) and the
//! Telegram auth `sessions` table (issue #5). Credentials are referenced,
//! never stored raw (PRD section 12).

use std::path::Path;
use std::sync::Mutex;

use rusqlite::ffi::{Error as FfiError, SQLITE_CANTOPEN, SQLITE_CONSTRAINT};
use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ValueRef};
use rusqlite::Error as SqliteError;
use rusqlite::OptionalExtension;
use serde::Serialize;

const BROWSER_SESSION_COLUMNS: &str =
    "id, user_id, display_name, status, profile_storage_reference, created_at, updated_at";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserSessionStatus {
    Stopped,
    Starting,
    Running,
    Stopping,
    Failed,
    Crashed,
}

impl BrowserSessionStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Stopping => "stopping",
            Self::Failed => "failed",
            Self::Crashed => "crashed",
        }
    }
}

impl FromSql for BrowserSessionStatus {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let value = value.as_str()?;
        match value {
            "stopped" | "ready" => Ok(Self::Stopped),
            "starting" => Ok(Self::Starting),
            "running" => Ok(Self::Running),
            "stopping" => Ok(Self::Stopping),
            "failed" => Ok(Self::Failed),
            "crashed" => Ok(Self::Crashed),
            _ => Err(FromSqlError::Other(Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("unknown browser session status: {value}"),
            )))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserSessionRecord {
    pub id: i64,
    pub user_id: i64,
    pub display_name: String,
    pub status: BrowserSessionStatus,
    pub profile_storage_reference: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Ordered schema migrations; `MIGRATIONS[n]` upgrades schema version n to
/// n+1. The applied count is tracked by `PRAGMA user_version` (stored in the
/// DB header — no tracking table).
const MIGRATIONS: &[&str] = &[
    // 001: initial schema (PRD section 10). Credential fields hold opaque
    // references into secure storage, never raw secrets.
    "CREATE TABLE users (
        id            INTEGER PRIMARY KEY,
        email         TEXT NOT NULL UNIQUE,
        password_hash TEXT,
        created_at    TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    );
    CREATE TABLE browser_sessions (
        id                        INTEGER PRIMARY KEY,
        user_id                   INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        status                    TEXT NOT NULL,
        profile_storage_reference TEXT,
        display_name              TEXT NOT NULL,
        created_at                TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        updated_at                TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    );
    CREATE TABLE tasks (
        id                 INTEGER PRIMARY KEY,
        user_id            INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        browser_session_id INTEGER REFERENCES browser_sessions(id) ON DELETE SET NULL,
        instruction        TEXT NOT NULL,
        status             TEXT NOT NULL,
        plan               TEXT CHECK (plan IS NULL OR length(plan) <= 65536),
        result             TEXT CHECK (result IS NULL OR length(result) <= 65536),
        error              TEXT,
        created_at         TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        updated_at         TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    );
    CREATE TABLE task_events (
        id         INTEGER PRIMARY KEY,
        task_id    INTEGER NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
        event_type TEXT NOT NULL,
        summary    TEXT NOT NULL CHECK (length(summary) <= 1024),
        timestamp  TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    );
    CREATE TABLE providers (
        id                   INTEGER PRIMARY KEY,
        user_id              INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        provider_type        TEXT NOT NULL,
        display_name         TEXT NOT NULL,
        endpoint             TEXT,
        credential_reference TEXT,
        created_at           TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    );
    CREATE TABLE models (
        id               INTEGER PRIMARY KEY,
        provider_id      INTEGER NOT NULL REFERENCES providers(id) ON DELETE CASCADE,
        model_identifier TEXT NOT NULL,
        capabilities     TEXT NOT NULL DEFAULT '{}',
        enabled          INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
        UNIQUE (provider_id, model_identifier)
    );",
    // 002: Telegram auth (issue #5). SQLite cannot drop a column constraint,
    // so users is rebuilt — email becomes nullable (Telegram identities have
    // no email) but stays UNIQUE (PRD keeps email as a user identity field;
    // SQLite permits multiple NULLs under a UNIQUE constraint) — and Telegram
    // identity columns are added. Sessions stores issued login sessions keyed
    // by their token hash.
    "CREATE TABLE users_new (
        id                INTEGER PRIMARY KEY,
        email             TEXT UNIQUE,
        password_hash     TEXT,
        telegram_user_id  INTEGER UNIQUE,
        telegram_username TEXT,
        created_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
    );
    INSERT INTO users_new (id, email, password_hash, created_at)
        SELECT id, email, password_hash, created_at FROM users;
    DROP TABLE users;
    ALTER TABLE users_new RENAME TO users;
    CREATE TABLE sessions (
        id                TEXT PRIMARY KEY,
        user_id           INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        device_token_hash TEXT,
        created_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
        expires_at        TEXT NOT NULL
    );
    CREATE INDEX idx_sessions_user_id ON sessions(user_id);
    CREATE INDEX idx_sessions_expires_at ON sessions(expires_at);",
];

/// Handle to the SQLite database: one mutex-guarded connection (rusqlite
/// `Connection` is not `Sync`; a single connection fits SQLite's
/// single-writer model without a pool dependency).
///
/// `Debug` shows only the connection handle, never database contents.
#[derive(Debug)]
pub struct Db(Mutex<rusqlite::Connection>);

impl Db {
    /// Open (creating the file and any missing parent directories) with
    /// `PRAGMA foreign_keys = ON`.
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|err| {
                    SqliteError::SqliteFailure(
                        FfiError::new(SQLITE_CANTOPEN),
                        Some(format!(
                            "cannot create directory {}: {err}",
                            parent.display()
                        )),
                    )
                })?;
            }
        }
        let conn = rusqlite::Connection::open(path)?;
        enable_foreign_keys(&conn)?;
        Ok(Db(Mutex::new(conn)))
    }

    /// Open an in-memory database with the same pragmas.
    pub fn open_in_memory() -> rusqlite::Result<Self> {
        let conn = rusqlite::Connection::open_in_memory()?;
        enable_foreign_keys(&conn)?;
        Ok(Db(Mutex::new(conn)))
    }

    /// Apply every migration after the current `PRAGMA user_version`; each
    /// migration runs in its own transaction with the version bump inside
    /// it, so an interrupted run leaves either the old or the new version,
    /// never partial DDL. Foreign key enforcement is disabled for the run —
    /// rebuilding a table means dropping the old one, and an enforced DROP
    /// performs an implicit DELETE whose ON DELETE CASCADE actions would
    /// wipe dependent rows (sqlite.org/lang_altertable.html, item 1) — and
    /// `foreign_key_check` must come back clean before enforcement is
    /// restored. Re-running when everything is applied is a no-op. Returns
    /// the resulting schema version.
    pub fn migrate(&self) -> rusqlite::Result<i64> {
        let mut conn = self.0.lock().expect("persistence mutex poisoned");
        let current: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        let start = current.max(0).min(MIGRATIONS.len() as i64) as usize;
        if start == MIGRATIONS.len() {
            return Ok(MIGRATIONS.len() as i64);
        }
        // The pragma is a no-op inside a transaction, so enforcement is
        // toggled on the connection around the per-migration transactions.
        conn.execute_batch("PRAGMA foreign_keys = OFF;")?;
        let outcome = apply_migrations(&mut conn, start)
            .and_then(|version| ensure_foreign_keys_hold(&conn).map(|()| version));
        // Restore enforcement even after a failed migration: the connection
        // serves all later database work.
        enable_foreign_keys(&conn)?;
        outcome
    }

    /// Current schema version (`PRAGMA user_version`).
    pub fn schema_version(&self) -> rusqlite::Result<i64> {
        self.0
            .lock()
            .expect("persistence mutex poisoned")
            .query_row("PRAGMA user_version", [], |row| row.get(0))
    }

    /// Run `f` with the underlying connection: escape hatch for arbitrary SQL
    /// (e.g. auth-store statements and assertions in tests) that has no
    /// dedicated method. Deliberately not part of the public API surface;
    /// never call another `Db` method from inside `f` — the mutex is already
    /// held and is not re-entrant.
    #[doc(hidden)]
    pub fn with_connection<T>(
        &self,
        f: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T> {
        let conn = self.0.lock().expect("persistence mutex poisoned");
        f(&conn)
    }

    pub fn create_browser_session(
        &self,
        user_id: i64,
        display_name: &str,
    ) -> rusqlite::Result<BrowserSessionRecord> {
        self.with_connection(|conn| {
            conn.execute(
                "INSERT INTO browser_sessions (user_id, status, display_name)
                 VALUES (?1, ?2, ?3)",
                rusqlite::params![
                    user_id,
                    BrowserSessionStatus::Stopped.as_str(),
                    display_name
                ],
            )?;
            let id = conn.last_insert_rowid();
            conn.query_row(
                &format!("SELECT {BROWSER_SESSION_COLUMNS} FROM browser_sessions WHERE id = ?1"),
                [id],
                browser_session_from_row,
            )
        })
    }

    pub fn list_browser_sessions(
        &self,
        user_id: i64,
    ) -> rusqlite::Result<Vec<BrowserSessionRecord>> {
        self.with_connection(|conn| {
            let mut statement = conn.prepare(&format!(
                "SELECT {BROWSER_SESSION_COLUMNS}
                 FROM browser_sessions WHERE user_id = ?1 ORDER BY id"
            ))?;
            let sessions = statement
                .query_map([user_id], browser_session_from_row)?
                .collect();
            sessions
        })
    }

    pub fn get_browser_session(
        &self,
        id: i64,
        user_id: i64,
    ) -> rusqlite::Result<Option<BrowserSessionRecord>> {
        self.with_connection(|conn| {
            conn.query_row(
                &format!(
                    "SELECT {BROWSER_SESSION_COLUMNS}
                     FROM browser_sessions WHERE id = ?1 AND user_id = ?2"
                ),
                rusqlite::params![id, user_id],
                browser_session_from_row,
            )
            .optional()
        })
    }

    pub fn transition_browser_session(
        &self,
        id: i64,
        user_id: i64,
        expected: &[BrowserSessionStatus],
        next: BrowserSessionStatus,
        profile_reference: Option<&str>,
    ) -> rusqlite::Result<Option<BrowserSessionRecord>> {
        let mut conn = self.0.lock().expect("persistence mutex poisoned");
        let transaction = conn.transaction()?;
        let current = transaction
            .query_row(
                &format!(
                    "SELECT {BROWSER_SESSION_COLUMNS}
                     FROM browser_sessions WHERE id = ?1 AND user_id = ?2"
                ),
                rusqlite::params![id, user_id],
                browser_session_from_row,
            )
            .optional()?;
        let Some(current) = current else {
            return Ok(None);
        };
        if !expected.contains(&current.status) {
            return Ok(None);
        }

        let changed = transaction.execute(
            "UPDATE browser_sessions
             SET status = ?1,
                 profile_storage_reference = COALESCE(?2, profile_storage_reference),
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             WHERE id = ?3 AND user_id = ?4 AND status = ?5",
            rusqlite::params![
                next.as_str(),
                profile_reference,
                id,
                user_id,
                current.status.as_str()
            ],
        )?;
        if changed != 1 {
            return Ok(None);
        }

        let updated = transaction.query_row(
            &format!("SELECT {BROWSER_SESSION_COLUMNS} FROM browser_sessions WHERE id = ?1"),
            [id],
            browser_session_from_row,
        )?;
        transaction.commit()?;
        Ok(Some(updated))
    }

    pub fn delete_browser_session(&self, id: i64, user_id: i64) -> rusqlite::Result<bool> {
        self.with_connection(|conn| {
            Ok(conn.execute(
                "DELETE FROM browser_sessions WHERE id = ?1 AND user_id = ?2",
                rusqlite::params![id, user_id],
            )? == 1)
        })
    }

    pub fn recover_browser_sessions(&self) -> rusqlite::Result<usize> {
        self.with_connection(|conn| {
            conn.execute(
                "UPDATE browser_sessions
                 SET status = CASE
                     WHEN status = 'ready' THEN 'stopped'
                     ELSE 'failed'
                 END,
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                 WHERE status IN ('starting', 'running', 'stopping', 'ready')",
                [],
            )
        })
    }
}

fn browser_session_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<BrowserSessionRecord> {
    Ok(BrowserSessionRecord {
        id: row.get(0)?,
        user_id: row.get(1)?,
        display_name: row.get(2)?,
        status: row.get(3)?,
        profile_storage_reference: row.get(4)?,
        created_at: row.get(5)?,
        updated_at: row.get(6)?,
    })
}

fn enable_foreign_keys(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    conn.execute_batch("PRAGMA foreign_keys = ON;")
}

/// Apply `MIGRATIONS[start..]` in order; each migration runs in its own
/// transaction with the version bump inside it.
fn apply_migrations(conn: &mut rusqlite::Connection, start: usize) -> rusqlite::Result<i64> {
    for (index, sql) in MIGRATIONS.iter().enumerate().skip(start) {
        let version = (index + 1) as i64;
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", version)?;
        tx.commit()?;
    }
    Ok(MIGRATIONS.len() as i64)
}

/// `PRAGMA foreign_key_check` yields one row per unresolved parent/child
/// reference; run after migrations (which execute with enforcement off) so
/// violations enabled by that window fail the run.
fn ensure_foreign_keys_hold(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    let mut stmt = conn.prepare("PRAGMA foreign_key_check")?;
    let mut rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    match rows.next() {
        Some(Ok(table)) => Err(SqliteError::SqliteFailure(
            FfiError::new(SQLITE_CONSTRAINT),
            Some(format!(
                "foreign key violation in table {table} after migrations"
            )),
        )),
        Some(Err(err)) => Err(err),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::{BrowserSessionStatus, Db, MIGRATIONS};
    use std::path::PathBuf;

    fn migrated_db() -> Db {
        let db = Db::open_in_memory().unwrap();
        db.migrate().unwrap();
        db
    }

    fn insert_user(db: &Db, telegram_id: i64, username: &str) -> i64 {
        crate::auth::upsert_telegram_user(db, telegram_id, username).unwrap()
    }

    /// Temp directory for test databases, following the repo idiom in
    /// `src/server.rs` tests (process id + subsecond nanos).
    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "xba-persist-test-{}-{}-{}",
            std::process::id(),
            tag,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .subsec_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// User-table names in schema order (system tables excluded).
    fn table_names(db: &Db) -> Vec<String> {
        let conn = db.0.lock().expect("persistence mutex poisoned");
        let mut stmt = conn
            .prepare(
                "SELECT name FROM sqlite_master
                 WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
                 ORDER BY name",
            )
            .unwrap();
        stmt.query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    }

    /// Column names of `table`, in declared order.
    fn column_names(db: &Db, table: &str) -> Vec<String> {
        let conn = db.0.lock().expect("persistence mutex poisoned");
        let mut stmt = conn
            .prepare(&format!("PRAGMA table_info({table})"))
            .unwrap();
        stmt.query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    }

    #[test]
    fn fresh_db_migrates_to_full_schema() {
        let dir = temp_dir("fresh");
        let db = Db::open(&dir.join("xba.db")).unwrap();
        assert_eq!(db.migrate().unwrap(), 2);
        assert_eq!(
            table_names(&db),
            [
                "browser_sessions",
                "models",
                "providers",
                "sessions",
                "task_events",
                "tasks",
                "users"
            ]
        );
    }

    #[test]
    fn schema_columns_match_prd_section_10() {
        let dir = temp_dir("columns");
        let db = Db::open(&dir.join("xba.db")).unwrap();
        db.migrate().unwrap();
        let expected: &[(&str, &[&str])] = &[
            (
                "users",
                &[
                    "id",
                    "email",
                    "password_hash",
                    "telegram_user_id",
                    "telegram_username",
                    "created_at",
                ],
            ),
            (
                "browser_sessions",
                &[
                    "id",
                    "user_id",
                    "status",
                    "profile_storage_reference",
                    "display_name",
                    "created_at",
                    "updated_at",
                ],
            ),
            (
                "tasks",
                &[
                    "id",
                    "user_id",
                    "browser_session_id",
                    "instruction",
                    "status",
                    "plan",
                    "result",
                    "error",
                    "created_at",
                    "updated_at",
                ],
            ),
            (
                "task_events",
                &["id", "task_id", "event_type", "summary", "timestamp"],
            ),
            (
                "providers",
                &[
                    "id",
                    "user_id",
                    "provider_type",
                    "display_name",
                    "endpoint",
                    "credential_reference",
                    "created_at",
                ],
            ),
            (
                "models",
                &[
                    "id",
                    "provider_id",
                    "model_identifier",
                    "capabilities",
                    "enabled",
                ],
            ),
            (
                "sessions",
                &[
                    "id",
                    "user_id",
                    "device_token_hash",
                    "created_at",
                    "expires_at",
                ],
            ),
        ];
        for (table, columns) in expected {
            let names = column_names(&db, table);
            let expected_names: Vec<String> = columns.iter().map(|c| c.to_string()).collect();
            assert_eq!(names, expected_names, "table {table}");
        }
    }

    #[test]
    fn users_email_is_nullable_after_migration_002() {
        // INSERT INTO users (password_hash) VALUES (NULL) succeeds (no email,
        // no telegram id yet) and PRAGMA table_info(users) row for email shows
        // notnull == 0
        let dir = temp_dir("email-nullable");
        let db = Db::open(&dir.join("xba.db")).unwrap();
        db.migrate().unwrap();
        let conn = db.0.lock().expect("persistence mutex poisoned");
        conn.execute("INSERT INTO users (password_hash) VALUES (NULL)", [])
            .unwrap();
        let notnull: i64 = conn
            .query_row(
                "SELECT \"notnull\" FROM pragma_table_info('users') WHERE name = 'email'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(notnull, 0);
    }

    #[test]
    fn users_email_stays_unique_after_migration_002() {
        let dir = temp_dir("email-unique");
        let db = Db::open(&dir.join("xba.db")).unwrap();
        db.migrate().unwrap();
        let conn = db.0.lock().expect("persistence mutex poisoned");
        conn.execute("INSERT INTO users (email) VALUES ('user@example.com')", [])
            .unwrap();
        // Telegram-only users have no email; several NULLs remain allowed.
        conn.execute("INSERT INTO users (email) VALUES (NULL)", [])
            .unwrap();
        conn.execute("INSERT INTO users (email) VALUES (NULL)", [])
            .unwrap();
        assert!(
            conn.execute("INSERT INTO users (email) VALUES ('user@example.com')", [])
                .is_err(),
            "duplicate email must violate the UNIQUE constraint"
        );
    }

    #[test]
    fn sessions_cascade_delete_with_user() {
        // insert user + session, DELETE the user, sessions row count == 0
        let dir = temp_dir("cascade");
        let db = Db::open(&dir.join("xba.db")).unwrap();
        db.migrate().unwrap();
        let conn = db.0.lock().expect("persistence mutex poisoned");
        conn.execute("INSERT INTO users (email) VALUES ('user@example.com')", [])
            .unwrap();
        conn.execute(
            "INSERT INTO sessions (id, user_id, expires_at)
             VALUES ('sess-1', 1, '2027-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        conn.execute("DELETE FROM users WHERE id = 1", []).unwrap();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn rebuild_migration_preserves_child_rows() {
        // Regression: with foreign keys enforced, migration 002's
        // `DROP TABLE users` performed an implicit DELETE FROM whose
        // ON DELETE CASCADE actions wiped dependent rows. Migrations must run
        // with enforcement off and leave `foreign_key_check` clean.
        let dir = temp_dir("rebuild");
        let db = Db::open(&dir.join("xba.db")).unwrap();
        {
            let conn = db.0.lock().expect("persistence mutex poisoned");
            conn.execute_batch(MIGRATIONS[0]).unwrap();
            conn.pragma_update(None, "user_version", 1).unwrap();
            conn.execute("INSERT INTO users (email) VALUES ('user@example.com')", [])
                .unwrap();
            conn.execute(
                "INSERT INTO tasks (user_id, instruction, status) VALUES (1, 'do thing', 'new')",
                [],
            )
            .unwrap();
        }
        db.migrate().unwrap();
        assert_eq!(
            column_names(&db, "users"),
            [
                "id",
                "email",
                "password_hash",
                "telegram_user_id",
                "telegram_username",
                "created_at"
            ]
        );
        let conn = db.0.lock().expect("persistence mutex poisoned");
        let users: i64 = conn
            .query_row("SELECT COUNT(*) FROM users", [], |row| row.get(0))
            .unwrap();
        assert_eq!(users, 1);
        let tasks: i64 = conn
            .query_row("SELECT COUNT(*) FROM tasks", [], |row| row.get(0))
            .unwrap();
        assert_eq!(tasks, 1);
        let foreign_keys: i64 = conn
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
            .unwrap();
        assert_eq!(foreign_keys, 1);
        let mut stmt = conn.prepare("PRAGMA foreign_key_check").unwrap();
        let violations = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .count();
        assert_eq!(violations, 0);
    }

    #[test]
    fn migrate_is_idempotent() {
        let dir = temp_dir("idempotent");
        let db = Db::open(&dir.join("xba.db")).unwrap();
        assert_eq!(db.migrate().unwrap(), 2);
        assert_eq!(db.migrate().unwrap(), 2);
        assert_eq!(
            table_names(&db),
            [
                "browser_sessions",
                "models",
                "providers",
                "sessions",
                "task_events",
                "tasks",
                "users"
            ]
        );
    }

    #[test]
    fn empty_file_upgrades_to_full_schema() {
        let dir = temp_dir("empty");
        let path = dir.join("xba.db");
        std::fs::write(&path, b"").unwrap();
        let db = Db::open(&path).unwrap();
        assert_eq!(db.migrate().unwrap(), 2);
        assert!(table_names(&db).iter().any(|name| name == "users"));
    }

    #[test]
    fn foreign_keys_enforced() {
        let dir = temp_dir("fkeys");
        let db = Db::open(&dir.join("xba.db")).unwrap();
        db.migrate().unwrap();
        let conn = db.0.lock().expect("persistence mutex poisoned");
        conn.execute("INSERT INTO users (email) VALUES ('user@example.com')", [])
            .unwrap();
        conn.execute(
            "INSERT INTO tasks (user_id, instruction, status) VALUES (1, 'do thing', 'new')",
            [],
        )
        .unwrap();
        assert!(conn
            .execute(
                "INSERT INTO tasks (user_id, instruction, status) VALUES (999, 'orphan', 'new')",
                [],
            )
            .is_err());
        assert!(conn
            .execute(
                "INSERT INTO models (provider_id, model_identifier) VALUES (999, 'orphan-model')",
                [],
            )
            .is_err());
        conn.execute("DELETE FROM users WHERE id = 1", []).unwrap();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM tasks", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn open_creates_missing_parent_directories() {
        let dir = temp_dir("parents");
        let db = Db::open(&dir.join("nested/data/xba.db")).unwrap();
        assert_eq!(db.schema_version().unwrap(), 0);
    }

    #[test]
    fn in_memory_db_migrates() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(db.migrate().unwrap(), 2);
    }

    #[test]
    fn create_browser_session_is_stopped_and_owned_by_creator() {
        let db = migrated_db();
        let user_id = insert_user(&db, 101, "alice");
        let session = db.create_browser_session(user_id, "Research").unwrap();

        assert_eq!(session.user_id, user_id);
        assert_eq!(session.display_name, "Research");
        assert_eq!(session.status, BrowserSessionStatus::Stopped);
        assert_eq!(
            db.get_browser_session(session.id, user_id).unwrap(),
            Some(session)
        );
    }

    #[test]
    fn list_browser_sessions_returns_only_the_callers_rows() {
        let db = migrated_db();
        let alice = insert_user(&db, 102, "alice");
        let bob = insert_user(&db, 103, "bob");
        let alice_session = db.create_browser_session(alice, "Alice").unwrap();
        let bob_session = db.create_browser_session(bob, "Bob").unwrap();

        assert_eq!(
            db.list_browser_sessions(alice).unwrap(),
            vec![alice_session]
        );
        assert_eq!(db.list_browser_sessions(bob).unwrap(), vec![bob_session]);
    }

    #[test]
    fn browser_session_transition_requires_owner_and_expected_state() {
        let db = migrated_db();
        let alice = insert_user(&db, 104, "alice");
        let bob = insert_user(&db, 105, "bob");
        let session = db.create_browser_session(alice, "Research").unwrap();

        assert!(db
            .transition_browser_session(
                session.id,
                bob,
                &[BrowserSessionStatus::Stopped],
                BrowserSessionStatus::Running,
                Some("browser-profiles/2/1"),
            )
            .unwrap()
            .is_none());
        assert!(db
            .transition_browser_session(
                session.id,
                alice,
                &[BrowserSessionStatus::Running],
                BrowserSessionStatus::Stopping,
                None,
            )
            .unwrap()
            .is_none());
        assert_eq!(
            db.get_browser_session(session.id, alice).unwrap(),
            Some(session)
        );
    }

    #[test]
    fn delete_browser_session_is_owner_scoped() {
        let db = migrated_db();
        let alice = insert_user(&db, 106, "alice");
        let bob = insert_user(&db, 107, "bob");
        let session = db.create_browser_session(alice, "Research").unwrap();

        assert!(!db.delete_browser_session(session.id, bob).unwrap());
        assert!(db.get_browser_session(session.id, alice).unwrap().is_some());
        assert!(db.delete_browser_session(session.id, alice).unwrap());
        assert!(db.get_browser_session(session.id, alice).unwrap().is_none());
    }

    #[test]
    fn recovery_marks_stale_browser_states_and_normalizes_legacy_ready() {
        let db = migrated_db();
        let alice = insert_user(&db, 108, "alice");
        let bob = insert_user(&db, 109, "bob");
        db.with_connection(|connection| {
            connection.execute(
                "INSERT INTO browser_sessions (user_id, status, display_name)
                 VALUES (?1, 'running', 'Running'),
                        (?1, 'starting', 'Starting'),
                        (?1, 'stopping', 'Stopping'),
                        (?1, 'ready', 'Legacy'),
                        (?2, 'stopped', 'Stopped')",
                rusqlite::params![alice, bob],
            )?;
            Ok(())
        })
        .unwrap();

        assert_eq!(db.recover_browser_sessions().unwrap(), 4);
        assert_eq!(
            db.list_browser_sessions(alice)
                .unwrap()
                .iter()
                .map(|session| session.status)
                .collect::<Vec<_>>(),
            vec![
                BrowserSessionStatus::Failed,
                BrowserSessionStatus::Failed,
                BrowserSessionStatus::Failed,
                BrowserSessionStatus::Stopped,
            ]
        );
        assert_eq!(
            db.list_browser_sessions(bob).unwrap()[0].status,
            BrowserSessionStatus::Stopped
        );
    }
}
