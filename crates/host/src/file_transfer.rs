use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

use rd_protocol::file_transfer::{FileReply, FileRequest, FILE_CHUNK_BYTES, MAX_FILE_BYTES};
use sha2::{Digest, Sha256};

struct Transfer {
    file: Option<File>,
    temporary: PathBuf,
    destination: PathBuf,
    expected_hash: String,
    size: u64,
    received: u64,
    hash: Sha256,
}

impl Drop for Transfer {
    fn drop(&mut self) {
        drop(self.file.take());
        let _ = fs::remove_file(&self.temporary);
    }
}

pub(super) struct Receiver {
    directory: Option<PathBuf>,
    active: Option<Transfer>,
}

fn valid_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 200 || name.starts_with('.') || name.ends_with(['.', ' '])
        || name.chars().any(|c| c.is_control() || "/\\:<>\"|?*".contains(c))
    {
        return false;
    }
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        && !(stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(stem.as_bytes()[3], b'1'..=b'9'))
}

impl Receiver {
    pub(super) fn new(directory: Option<PathBuf>) -> Self {
        Self { directory, active: None }
    }

    pub(super) fn cancel(&mut self) { self.active = None; }

    pub(super) fn receive(&mut self, binary: bool, data: &[u8]) -> FileReply {
        match self.process(binary, data) {
            Ok(reply) => reply,
            Err(message) => {
                self.cancel();
                FileReply::Error { message: message.into() }
            }
        }
    }

    fn process(&mut self, binary: bool, data: &[u8]) -> Result<FileReply, &'static str> {
        if binary {
            if data.is_empty() || data.len() > FILE_CHUNK_BYTES { return Err("分块大小无效"); }
            let transfer = self.active.as_mut().ok_or("尚未开始传输")?;
            if transfer.received + data.len() as u64 > transfer.size { return Err("文件大小超出声明"); }
            transfer.file.as_mut().ok_or("文件已关闭")?.write_all(data).map_err(|_| "写入文件失败")?;
            transfer.hash.update(data);
            transfer.received += data.len() as u64;
            return Ok(FileReply::Ack { received: transfer.received });
        }
        if data.len() > 4096 { return Err("请求过大"); }
        let request: FileRequest = serde_json::from_slice(data).map_err(|_| "请求格式无效")?;
        match request {
            FileRequest::Start { name, size, sha256 } => {
                let directory = self.directory.as_ref().ok_or("被控端未开启文件接收")?;
                if self.active.is_some() { return Err("已有文件正在传输"); }
                if !valid_name(&name) || size > MAX_FILE_BYTES || sha256.len() != 64
                    || !sha256.bytes().all(|b| b.is_ascii_hexdigit())
                { return Err("文件信息无效"); }
                fs::create_dir_all(directory).map_err(|_| "无法创建接收目录")?;
                let destination = directory.join(name);
                if destination.try_exists().map_err(|_| "无法检查目标文件")? { return Err("目标文件已存在"); }
                let temporary = directory.join(format!(".rpdesk-{}.part", uuid::Uuid::new_v4()));
                let file = OpenOptions::new().write(true).create_new(true).open(&temporary)
                    .map_err(|_| "无法创建临时文件")?;
                self.active = Some(Transfer {
                    file: Some(file), temporary, destination, expected_hash: sha256.to_ascii_lowercase(),
                    size, received: 0, hash: Sha256::new(),
                });
                Ok(FileReply::Ack { received: 0 })
            }
            FileRequest::Finish => {
                let mut transfer = self.active.take().ok_or("尚未开始传输")?;
                let digest = hex::encode(transfer.hash.clone().finalize());
                if transfer.received != transfer.size || digest != transfer.expected_hash { return Err("文件大小或校验值不匹配"); }
                transfer.file.take().ok_or("文件已关闭")?.sync_all().map_err(|_| "保存文件失败")?;
                // A hard link publishes the completed file without replacing an existing destination.
                fs::hard_link(&transfer.temporary, &transfer.destination).map_err(|_| "无法保存文件，目标可能已存在")?;
                Ok(FileReply::Complete)
            }
            FileRequest::Cancel => {
                self.cancel();
                Ok(FileReply::Cancelled)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(receiver: &mut Receiver, request: FileRequest) -> FileReply {
        receiver.receive(false, &serde_json::to_vec(&request).unwrap())
    }

    #[test]
    fn rejects_unsafe_names_and_disabled_receive() {
        for name in ["../secret", "a/b", "a\\b", "CON.txt", "LPT1", ".hidden", "a:", "name."] {
            assert!(!valid_name(name), "{name}");
        }
        assert!(valid_name("报告.txt"));
        let mut receiver = Receiver::new(None);
        assert!(matches!(request(&mut receiver, FileRequest::Start { name: "a".into(), size: 0, sha256: "0".repeat(64) }), FileReply::Error { .. }));
    }

    #[test]
    fn verifies_and_publishes_without_overwriting() {
        let dir = std::env::temp_dir().join(format!("rpdesk-test-{}", uuid::Uuid::new_v4()));
        let mut receiver = Receiver::new(Some(dir.clone()));
        let data = b"hello";
        let start = || FileRequest::Start { name: "hello.txt".into(), size: 5, sha256: hex::encode(Sha256::digest(data)) };
        assert!(matches!(request(&mut receiver, start()), FileReply::Ack { received: 0 }));
        assert!(matches!(receiver.receive(true, data), FileReply::Ack { received: 5 }));
        assert!(matches!(request(&mut receiver, FileRequest::Finish), FileReply::Complete));
        assert_eq!(fs::read(dir.join("hello.txt")).unwrap(), data);
        assert!(matches!(request(&mut receiver, start()), FileReply::Error { .. }));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cleans_up_on_hash_failure_and_cancel() {
        let dir = std::env::temp_dir().join(format!("rpdesk-test-{}", uuid::Uuid::new_v4()));
        let mut receiver = Receiver::new(Some(dir.clone()));
        let start = || FileRequest::Start { name: "a".into(), size: 1, sha256: "0".repeat(64) };
        request(&mut receiver, start());
        receiver.receive(true, b"x");
        assert!(matches!(request(&mut receiver, FileRequest::Finish), FileReply::Error { .. }));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        request(&mut receiver, start());
        request(&mut receiver, FileRequest::Cancel);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        fs::remove_dir_all(dir).unwrap();
    }
}
