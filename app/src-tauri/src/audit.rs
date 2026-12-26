use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    pub timestamp: u64,
    pub peer: String,
    pub outcome: String,
}

fn lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

pub fn record(path: &Path, peer: &str, authorized: bool) -> Result<(), String> {
    let _guard = lock().lock().map_err(|e| e.to_string())?;
    let peer = if peer.len() == 9 && peer.bytes().all(|b| b.is_ascii_digit()) { peer } else { "unknown" };
    let entry = Entry {
        timestamp: SystemTime::now().duration_since(UNIX_EPOCH).map_err(|e| e.to_string())?.as_secs(),
        peer: peer.into(), outcome: if authorized { "authorized" } else { "denied" }.into(),
    };
    if let Some(parent) = path.parent() { fs::create_dir_all(parent).map_err(|e| e.to_string())?; }
    if fs::metadata(path).is_ok_and(|m| m.len() >= 128 * 1024) {
        let previous = path.with_extension("jsonl.1");
        if previous.exists() { fs::remove_file(&previous).map_err(|e| e.to_string())?; }
        fs::rename(path, previous).map_err(|e| e.to_string())?;
    }
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|e| e.to_string())?;
    let mut line = serde_json::to_vec(&entry).map_err(|e| e.to_string())?;
    line.push(b'\n');
    file.write_all(&line).map_err(|e| e.to_string())
}

pub fn recent(path: &Path) -> Result<Vec<Entry>, String> {
    let _guard = lock().lock().map_err(|e| e.to_string())?;
    let mut entries = Vec::new();
    for file in [path.with_extension("jsonl.1"), path.to_path_buf()] {
        match fs::read_to_string(file) {
            Ok(text) => entries.extend(text.lines().filter_map(|line| serde_json::from_str::<Entry>(line).ok())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(entries.into_iter().rev().take(200).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn records_only_device_ids_and_outcomes() {
        let dir = std::env::temp_dir().join(format!("rpdesk-audit-{}", uuid::Uuid::new_v4()));
        let path = dir.join("access.jsonl");
        record(&path, "123456789", true).unwrap();
        record(&path, "untrusted\ninput", false).unwrap();
        let entries = recent(&path).unwrap();
        assert_eq!(entries[0].peer, "unknown");
        assert_eq!(entries[0].outcome, "denied");
        assert_eq!(entries[1].peer, "123456789");
        fs::remove_dir_all(dir).unwrap();
    }
}
