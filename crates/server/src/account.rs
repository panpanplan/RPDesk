use std::collections::HashSet;

use rand::Rng;
use ring::pbkdf2;
use rusqlite::{params, OptionalExtension};
use rd_protocol::signaling::{AccountAction, AccountData, AccountDevice};

use crate::db::DevicesDb;

const PASSWORD_ROUNDS: u32 = 600_000;
const DB_ERROR: &str = "账号服务暂时不可用";

fn username(value: &str) -> Result<String, String> {
    let value = value.trim().to_ascii_lowercase();
    if !(3..=32).contains(&value.len())
        || !value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err("账号须为 3 至 32 位字母、数字、下划线或短横线".into());
    }
    Ok(value)
}

fn device_name(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() || value.chars().count() > 64 || value.chars().any(char::is_control) {
        return Err("设备名称须为 1 至 64 个非控制字符".into());
    }
    Ok(value.to_owned())
}

fn derive(password: &str, salt: &[u8]) -> [u8; 32] {
    let mut hash = [0u8; 32];
    pbkdf2::derive(pbkdf2::PBKDF2_HMAC_SHA256,
        std::num::NonZeroU32::new(PASSWORD_ROUNDS).unwrap(),
        salt, password.as_bytes(), &mut hash);
    hash
}

/// Account authentication belongs to the registered WebSocket connection.
/// Device changes always use that connection's verified device identity.
pub fn execute(
    db: &DevicesDb,
    session: Option<i64>,
    current: &str,
    online: &HashSet<String>,
    action: AccountAction,
) -> (Option<i64>, Result<AccountData, String>) {
    // Password hashing runs outside the database lock so signaling can continue.
    let action = match action {
        AccountAction::Register { username: name, password } => {
            let result = (|| {
                if session.is_some() { return Err("请先退出当前账号".into()); }
                let name = username(&name)?;
                if !(12..=128).contains(&password.len()) {
                    return Err("密码长度须为 12 至 128 字节".into());
                }
                let salt: [u8; 16] = rand::rng().random();
                let hash = derive(&password, &salt);
                let conn = db.conn.lock().map_err(|_| DB_ERROR.to_string())?;
                match conn.execute(
                    "INSERT INTO accounts(username,salt,password_hash) VALUES (?1,?2,?3)",
                    params![name, &salt[..], &hash[..]],
                ) {
                    Ok(_) => {}
                    Err(rusqlite::Error::SqliteFailure(e, _))
                        if e.code == rusqlite::ErrorCode::ConstraintViolation =>
                            return Err("账号已存在".into()),
                    Err(_) => return Err(DB_ERROR.into()),
                }
                Ok((Some(conn.last_insert_rowid()), AccountData::Profile { username: name }))
            })();
            return match result {
                Ok((id, data)) => (id, Ok(data)),
                Err(error) => (session, Err(error)),
            };
        }
        AccountAction::Login { username: name, password } => {
            let result = (|| {
                if session.is_some() { return Err("请先退出当前账号".into()); }
                let name = username(&name)?;
                if password.len() > 128 { return Err("账号或密码错误".into()); }
                let row: Option<(i64, Vec<u8>, Vec<u8>)> = {
                    let conn = db.conn.lock().map_err(|_| DB_ERROR.to_string())?;
                    conn.query_row(
                        "SELECT id,salt,password_hash FROM accounts WHERE username=?1",
                        params![name], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    ).optional().map_err(|_| DB_ERROR.to_string())?
                };
                // Verify a dummy hash for unknown accounts as well.
                let (id, salt, hash) = row.unwrap_or((0, vec![0; 16], vec![0; 32]));
                let valid = pbkdf2::verify(pbkdf2::PBKDF2_HMAC_SHA256,
                    std::num::NonZeroU32::new(PASSWORD_ROUNDS).unwrap(),
                    &salt, password.as_bytes(), &hash).is_ok();
                if id == 0 || !valid { return Err("账号或密码错误".into()); }
                Ok((Some(id), AccountData::Profile { username: name }))
            })();
            return match result {
                Ok((id, data)) => (id, Ok(data)),
                Err(error) => (session, Err(error)),
            };
        }
        other => other,
    };
    let mut next = session;
    let result = (|| {
        let conn = db.conn.lock().map_err(|_| DB_ERROR.to_string())?;
        match action {
            AccountAction::Logout => {
                next = None;
                Ok(AccountData::Done)
            }
            action => {
                let id = session.ok_or("请先登录账号")?;
                match action {
                    AccountAction::List => {
                        let mut stmt = conn.prepare(
                            "SELECT device_id,name FROM account_devices WHERE account_id=?1 ORDER BY name,device_id"
                        ).map_err(|_| DB_ERROR.to_string())?;
                        let rows = stmt.query_map(params![id], |r| {
                            let device_id: String = r.get(0)?;
                            Ok(AccountDevice {
                                online: online.contains(&device_id),
                                current: device_id == current,
                                id: device_id,
                                name: r.get(1)?,
                            })
                        }).map_err(|_| DB_ERROR.to_string())?;
                        let devices = rows.collect::<Result<Vec<_>, _>>().map_err(|_| DB_ERROR.to_string())?;
                        Ok(AccountData::Devices { devices })
                    }
                    AccountAction::LinkCurrent { name } => {
                        let name = device_name(&name)?;
                        let owner: Option<i64> = conn.query_row(
                            "SELECT account_id FROM account_devices WHERE device_id=?1",
                            params![current], |r| r.get(0),
                        ).optional().map_err(|_| DB_ERROR.to_string())?;
                        if owner.is_some_and(|owner| owner != id) {
                            return Err("本机已绑定其他账号，请先从该账号解绑".into());
                        }
                        conn.execute(
                            "INSERT INTO account_devices(device_id,account_id,name) VALUES (?1,?2,?3)
                             ON CONFLICT(device_id) DO UPDATE SET name=excluded.name",
                            params![current, id, name],
                        ).map_err(|_| DB_ERROR.to_string())?;
                        Ok(AccountData::Done)
                    }
                    AccountAction::Rename { id: device, name } => {
                        let name = device_name(&name)?;
                        let count = conn.execute(
                            "UPDATE account_devices SET name=?1 WHERE device_id=?2 AND account_id=?3",
                            params![name, device, id],
                        ).map_err(|_| DB_ERROR.to_string())?;
                        if count == 0 { return Err("设备不存在".into()); }
                        Ok(AccountData::Done)
                    }
                    AccountAction::Remove { id: device } => {
                        let count = conn.execute(
                            "DELETE FROM account_devices WHERE device_id=?1 AND account_id=?2",
                            params![device, id],
                        ).map_err(|_| DB_ERROR.to_string())?;
                        if count == 0 { return Err("设备不存在".into()); }
                        Ok(AccountData::Done)
                    }
                    _ => Err("无效操作".into()),
                }
            }
        }
    })();
    (next, result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn act(db: &DevicesDb, session: Option<i64>, current: &str, action: AccountAction)
        -> (Option<i64>, Result<AccountData, String>)
    {
        execute(db, session, current, &HashSet::from([current.to_owned()]), action)
    }

    #[test]
    fn account_lifecycle_and_device_ownership() {
        let db = DevicesDb::open_in_memory().unwrap();
        let first = db.allocate("first-secret").unwrap();
        let second = db.allocate("second-secret").unwrap();
        let (alice, result) = act(&db, None, &first, AccountAction::Register {
            username: "Alice".into(), password: "a long test password".into(),
        });
        assert!(matches!(result, Ok(AccountData::Profile { username }) if username == "alice"));
        assert!(alice.is_some());
        assert!(act(&db, None, &first, AccountAction::List).1.is_err());
        assert!(act(&db, alice, &first, AccountAction::LinkCurrent { name: "Office".into() }).1.is_ok());
        let (devices, result) = act(&db, alice, &second, AccountAction::List);
        assert_eq!(devices, alice);
        assert!(matches!(result, Ok(AccountData::Devices { devices })
            if devices.len() == 1 && devices[0].id == first && !devices[0].online && !devices[0].current));
        let (bob, result) = act(&db, None, &second, AccountAction::Register {
            username: "bob".into(), password: "another long password".into(),
        });
        assert!(result.is_ok());
        assert!(act(&db, bob, &first, AccountAction::LinkCurrent { name: "Stolen".into() }).1.is_err());
        assert!(act(&db, bob, &second, AccountAction::Remove { id: first.clone() }).1.is_err());
        assert!(act(&db, bob, &second, AccountAction::Rename { id: first.clone(), name: "X".into() }).1.is_err());
        assert!(act(&db, alice, &second, AccountAction::Rename { id: first.clone(), name: "Home".into() }).1.is_ok());
        assert!(act(&db, alice, &second, AccountAction::LinkCurrent { name: "Laptop".into() }).1.is_ok());
        let (_, result) = act(&db, alice, &second, AccountAction::List);
        assert!(matches!(result, Ok(AccountData::Devices { devices })
            if devices.len() == 2 && devices.iter().any(|d| d.current && d.online && d.id == second)));
        let (logged_out, _) = act(&db, alice, &first, AccountAction::Logout);
        assert!(logged_out.is_none());
        let (_, wrong) = act(&db, None, &first, AccountAction::Login {
            username: "alice".into(), password: "incorrect".into(),
        });
        assert!(wrong.is_err());
        let (logged_in, result) = act(&db, None, &first, AccountAction::Login {
            username: "ALICE".into(), password: "a long test password".into(),
        });
        assert_eq!(logged_in, alice);
        assert!(result.is_ok());
        assert!(act(&db, alice, &first, AccountAction::Remove { id: second }).1.is_ok());
    }

    #[test]
    fn validates_credentials_and_device_names() {
        let db = DevicesDb::open_in_memory().unwrap();
        let id = db.allocate("secret").unwrap();
        assert!(act(&db, None, &id, AccountAction::Register {
            username: "bad name".into(), password: "a long test password".into(),
        }).1.is_err());
        assert!(act(&db, None, &id, AccountAction::Register {
            username: "valid".into(), password: "short".into(),
        }).1.is_err());
        assert!(device_name(" ").is_err());
        assert!(device_name("a\nb").is_err());
        assert!(device_name(&"界".repeat(65)).is_err());
    }
}
