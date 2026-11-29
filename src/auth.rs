//! Authentication store — token primitives, Telegram user upsert and the
//! SQLite session lifecycle (issue #5). Session tokens are 256 bits of OS
//! randomness handed to the browser as the `xba_session` cookie; only their
//! sha256 hex is persisted as the `sessions.id` primary key, so a database
//! dump never yields a usable credential. Expired rows are removed lazily on
//! lookup misses — no sweeper thread.

use chrono::Duration;
use rand::rngs::OsRng;
use rand::RngCore;
use rusqlite::OptionalExtension;
use sha2::{Digest, Sha256};

use crate::persistence::Db;

/// Browser cookie carrying the raw session token (issue #5).
pub const SESSION_COOKIE: &str = "xba_session";

/// Browser cookie carrying the CSRF token that must mirror the
/// [`CSRF_HEADER`] value on state-changing requests (issue #5).
pub const CSRF_COOKIE: &str = "xba_csrf";

/// Header carrying the CSRF token on state-changing requests (issue #5).
pub const CSRF_HEADER: &str = "x-csrf-token";

/// Generate a session token: 32 `OsRng` bytes, hex-encoded to 64 lowercase
/// characters. The value exists only in this return and the browser cookie;
/// the database stores [`hash_token`] of it.
pub fn generate_token() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// sha256 of `token`, hex-encoded to 64 lowercase characters — the form the
/// `sessions.id` primary key and `device_token_hash` column hold.
pub fn hash_token(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hex::encode(hasher.finalize())
}

/// Insert the Telegram identity, or refresh the username when the Telegram
/// id already has a row; returns the local `users.id` either way.
pub fn upsert_telegram_user(
    db: &Db,
    telegram_user_id: i64,
    telegram_username: &str,
) -> rusqlite::Result<i64> {
    db.with_connection(|conn| {
        conn.execute(
            "INSERT INTO users (telegram_user_id, telegram_username) VALUES (?1, ?2)
             ON CONFLICT (telegram_user_id) DO UPDATE SET
                 telegram_username = excluded.telegram_username",
            rusqlite::params![telegram_user_id, telegram_username],
        )?;
        conn.query_row(
            "SELECT id FROM users WHERE telegram_user_id = ?1",
            [telegram_user_id],
            |row| row.get(0),
        )
    })
}

/// A session row as returned by [`valid_session`] — everything a handler
/// needs besides the (unknown to the database) raw token.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredSession {
    /// Local user the session belongs to.
    pub user_id: i64,
    /// Telegram username of that user.
    pub telegram_username: String,
    /// sha256 hex of the device token that created the session.
    pub device_token_hash: String,
}

/// Create a session for `user_id` lasting `ttl_hours` and return the raw
/// token for the session cookie. Only [`hash_token`] of the token is
/// stored; `device_token_hash` is likewise a hash, never a raw device token.
pub fn create_session(
    db: &Db,
    user_id: i64,
    device_token_hash: &str,
    ttl_hours: u32,
) -> rusqlite::Result<String> {
    let token = generate_token();
    // Same fixed-width shape as SQLite's strftime('%Y-%m-%dT%H:%M:%fZ')
    // timestamps, so the lexicographic expiry comparisons in SQL hold.
    let expires_at = (chrono::Utc::now() + Duration::hours(i64::from(ttl_hours)))
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    db.with_connection(|conn| {
        conn.execute(
            "INSERT INTO sessions (id, user_id, device_token_hash, expires_at)
             VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![hash_token(&token), user_id, device_token_hash, expires_at],
        )?;
        Ok(token)
    })
}

/// Look up the session behind `raw_token` if it exists and is not expired.
/// On a miss (unknown token or expiry), expired rows are lazily deleted
/// first — sessions die by expiry, logout or user deletion, and nothing
/// sweeps them in the background.
pub fn valid_session(db: &Db, raw_token: &str) -> Option<StoredSession> {
    let stored = db
        .with_connection(|conn| {
            conn.query_row(
                "SELECT s.user_id, u.telegram_username, s.device_token_hash
                 FROM sessions s JOIN users u ON u.id = s.user_id
                 WHERE s.id = ?1
                   AND s.expires_at > strftime('%Y-%m-%dT%H:%M:%fZ','now')",
                [hash_token(raw_token)],
                |row| {
                    Ok(StoredSession {
                        user_id: row.get(0)?,
                        telegram_username: row.get(1)?,
                        device_token_hash: row.get(2)?,
                    })
                },
            )
            .optional()
        })
        .ok()
        .flatten();
    if stored.is_some() {
        return stored;
    }
    // Miss: drop every expired row while we are here.
    let _ = db.with_connection(|conn| {
        conn.execute(
            "DELETE FROM sessions WHERE expires_at <= strftime('%Y-%m-%dT%H:%M:%fZ','now')",
            [],
        )
    });
    None
}

/// Delete the session behind `raw_token` (logout). Deleting an unknown
/// token is still a success — the session is gone either way.
pub fn delete_session(db: &Db, raw_token: &str) -> rusqlite::Result<()> {
    db.with_connection(|conn| {
        conn.execute(
            "DELETE FROM sessions WHERE id = ?1",
            [hash_token(raw_token)],
        )?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fresh, fully migrated in-memory database for one test.
    fn test_db() -> Db {
        let db = Db::open_in_memory().unwrap();
        db.migrate().unwrap();
        db
    }

    #[test]
    fn generate_token_is_64_hex_and_unique() {
        let token = generate_token();
        assert_eq!(token.len(), 64);
        assert!(
            token.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')),
            "token must be 64 lowercase hex chars, got {token}"
        );
        assert_ne!(generate_token(), token, "tokens must not repeat");
    }

    #[test]
    fn hash_token_is_sha256_hex() {
        assert_eq!(
            hash_token("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn upsert_telegram_user_inserts_then_updates() {
        let db = test_db();
        let first = upsert_telegram_user(&db, 42, "alice").unwrap();
        let second = upsert_telegram_user(&db, 42, "alice-renamed").unwrap();
        assert_eq!(first, second, "same telegram id must map to one user row");
        db.with_connection(|conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM users WHERE telegram_user_id = 42",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(count, 1, "upsert must not duplicate the user row");
            let username: String = conn.query_row(
                "SELECT telegram_username FROM users WHERE telegram_user_id = 42",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(username, "alice-renamed");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn create_session_roundtrip_via_valid_session() {
        let db = test_db();
        let user_id = upsert_telegram_user(&db, 7, "bob").unwrap();
        let token = create_session(&db, user_id, "device-hash", 168).unwrap();
        assert_eq!(token.len(), 64);
        let stored = valid_session(&db, &token).expect("fresh session must validate");
        assert_eq!(
            stored,
            StoredSession {
                user_id,
                telegram_username: "bob".to_string(),
                device_token_hash: "device-hash".to_string(),
            }
        );
    }

    #[test]
    fn expired_session_is_rejected_and_deleted() {
        let db = test_db();
        let user_id = upsert_telegram_user(&db, 7, "bob").unwrap();
        let token = create_session(&db, user_id, "device-hash", 1).unwrap();
        db.with_connection(|conn| {
            conn.execute(
                "UPDATE sessions SET expires_at = strftime('%Y-%m-%dT%H:%M:%fZ','now','-1 hour')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        assert!(
            valid_session(&db, &token).is_none(),
            "expired session must not validate"
        );
        db.with_connection(|conn| {
            let count: i64 =
                conn.query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))?;
            assert_eq!(count, 0, "expired row must be lazily deleted on miss");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn delete_session_removes_row() {
        let db = test_db();
        let user_id = upsert_telegram_user(&db, 7, "bob").unwrap();
        let token = create_session(&db, user_id, "device-hash", 168).unwrap();
        delete_session(&db, &token).unwrap();
        assert!(valid_session(&db, &token).is_none());
        db.with_connection(|conn| {
            let count: i64 =
                conn.query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))?;
            assert_eq!(count, 0, "logout must remove the sessions row");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn unknown_token_returns_none() {
        let db = test_db();
        assert!(valid_session(&db, "not-a-real-token").is_none());
    }
}
