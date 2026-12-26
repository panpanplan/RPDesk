use std::sync::Mutex;
use rand::Rng;
use rusqlite::{params, Connection};

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

pub struct DevicesDb {
    pub(crate) conn: Mutex<Connection>,
}

impl DevicesDb {
    pub fn open(path: &str) -> Result<Self, DbError> {
        let conn = Connection::open(path)?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self, DbError> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self, DbError> {
        conn.execute_batch(
            "PRAGMA foreign_keys=ON;
            CREATE TABLE IF NOT EXISTS devices (
                id TEXT PRIMARY KEY,
                secret_hash TEXT NOT NULL,
                created INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS accounts (
                id INTEGER PRIMARY KEY,
                username TEXT NOT NULL UNIQUE,
                salt BLOB NOT NULL,
                password_hash BLOB NOT NULL
            );
            CREATE TABLE IF NOT EXISTS account_devices (
                device_id TEXT PRIMARY KEY REFERENCES devices(id) ON DELETE CASCADE,
                account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
                name TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS account_devices_account ON account_devices(account_id);",
        )?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    /// 分配一个未占用的 9 位数字 ID，存入 secret_hash。
    pub fn allocate(&self, secret_hash: &str) -> Result<String, DbError> {
        let conn = self.conn.lock().unwrap();
        loop {
            let id = format!("{}", rand::rng().random_range(100_000_000..1_000_000_000u32));
            let exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM devices WHERE id=?1)",
                params![id],
                |r| r.get(0),
            )?;
            if !exists {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
                conn.execute(
                    "INSERT INTO devices (id, secret_hash, created) VALUES (?1, ?2, ?3)",
                    params![id, secret_hash, now],
                )?;
                return Ok(id);
            }
        }
    }

    pub fn verify(&self, id: &str, secret_hash: &str) -> Result<bool, DbError> {
        let conn = self.conn.lock().unwrap();
        let stored: Option<String> = conn
            .query_row("SELECT secret_hash FROM devices WHERE id=?1", params![id], |r| r.get(0))
            .ok();
        Ok(stored.as_deref() == Some(secret_hash))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allocate_returns_nine_digits_and_verifies() {
        let db = DevicesDb::open_in_memory().unwrap();
        let id = db.allocate("hashA").unwrap();
        assert_eq!(id.len(), 9);
        assert!(id.chars().all(|c| c.is_ascii_digit()));
        assert!(db.verify(&id, "hashA").unwrap());
        assert!(!db.verify(&id, "wrong").unwrap());
        assert!(!db.verify("000000000", "hashA").unwrap());
    }

    #[test]
    fn allocate_ids_are_unique() {
        let db = DevicesDb::open_in_memory().unwrap();
        let a = db.allocate("h").unwrap();
        let b = db.allocate("h").unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn upgrades_existing_device_database_without_losing_identity() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE devices (id TEXT PRIMARY KEY, secret_hash TEXT NOT NULL, created INTEGER NOT NULL);
             INSERT INTO devices VALUES ('123456789', 'existing-secret', 1);"
        ).unwrap();
        let db = DevicesDb::init(conn).unwrap();
        assert!(db.verify("123456789", "existing-secret").unwrap());
        let conn = db.conn.lock().unwrap();
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM accounts", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 0);
    }
}
