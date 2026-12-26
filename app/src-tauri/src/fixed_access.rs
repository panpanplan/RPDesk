const SERVICE: &str = "com.remotedesktop.dev.fixed-access";

pub fn valid_secret(secret: &str) -> bool {
    secret.len() == 32 && secret.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

#[cfg(any(target_os = "macos", windows))]
fn entry(account: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new(SERVICE, account).map_err(|_| "无法访问系统凭据库".into())
}

#[cfg(any(target_os = "macos", windows))]
pub fn load(account: &str) -> Result<Option<String>, String> {
    match entry(account)?.get_password() {
        Ok(secret) if valid_secret(&secret) => Ok(Some(secret)),
        Ok(_) => Err("系统凭据库中的固定密码格式无效".into()),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(_) => Err("无法读取系统凭据库".into()),
    }
}

#[cfg(any(target_os = "macos", windows))]
pub fn save(account: &str, secret: &str) -> Result<(), String> {
    if !valid_secret(secret) { return Err("固定密码格式无效".into()); }
    entry(account)?.set_password(secret).map_err(|_| "无法保存系统凭据".into())
}

#[cfg(any(target_os = "macos", windows))]
pub fn remove(account: &str) -> Result<(), String> {
    match entry(account)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(_) => Err("无法删除系统凭据".into()),
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
pub fn load(_: &str) -> Result<Option<String>, String> { Ok(None) }
#[cfg(not(any(target_os = "macos", windows)))]
pub fn save(_: &str, _: &str) -> Result<(), String> { Err("当前平台不支持系统凭据库".into()) }
#[cfg(not(any(target_os = "macos", windows)))]
pub fn remove(_: &str) -> Result<(), String> { Ok(()) }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn generated_secrets_have_expected_format() {
        assert!(valid_secret(&uuid::Uuid::new_v4().simple().to_string()));
        assert!(!valid_secret("123456"));
        assert!(!valid_secret(&"z".repeat(32)));
    }
}
