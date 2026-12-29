use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::UNIX_EPOCH;

use rd_protocol::file_transfer::{
    valid_file_name, FileEntry, FileReply, FileRequest, FILE_CHUNK_BYTES, MAX_FILE_BYTES,
};
use sha2::{Digest, Sha256};

/// 被控端文件会话的出站消息：JSON 控制回复或二进制下载分块。
#[derive(Debug)]
pub(super) enum FileOutbound {
    Json(FileReply),
    Chunk(Vec<u8>),
}

struct Upload {
    file: Option<File>,
    temporary: PathBuf,
    destination: PathBuf,
    expected_hash: String,
    size: u64,
    received: u64,
    hash: Sha256,
}

impl Drop for Upload {
    fn drop(&mut self) {
        drop(self.file.take());
        let _ = fs::remove_file(&self.temporary);
    }
}

struct Download {
    req_id: u64,
    file: File,
    size: u64,
    sent: u64,
    hash: Sha256,
}

/// files 通道的完整会话状态机：目录浏览 + 上传接收 + 下载发送（同一时刻至多一个传输任务）。
pub(super) struct FileSession {
    /// 功能总开关：对应被控端「允许远程文件管理与双向传输」设置。
    /// false 时一切请求（含显式路径的浏览/下载/上传）均在入口拒绝。
    enabled: bool,
    /// 空路径请求对应的默认目录（app 数据目录下的 received-files）；仅 enabled 时有意义。
    default_dir: Option<PathBuf>,
    /// 浏览/传输监狱根：只有 default_dir（共享目录）本身。
    /// 开关开启后远程侧只能访问该目录内部，不再默认放开整个用户主目录。
    roots: Vec<PathBuf>,
    upload: Option<Upload>,
    download: Option<Download>,
}

/// 仅供测试：取用户主目录，用于验证共享目录之外的 home 路径会被监狱拒绝。
#[cfg(test)]
fn home_root() -> PathBuf {
    #[cfg(target_os = "windows")]
    if let Some(dir) = std::env::var_os("USERPROFILE") {
        return PathBuf::from(dir);
    }
    if let Some(dir) = std::env::var_os("HOME") {
        return PathBuf::from(dir);
    }
    std::env::temp_dir()
}

/// 词法规范化：消除 `.` 与 `..`（输入均先拼为绝对路径，pop 不会越过根）。
fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// 尽量解析符号链接：路径存在时直接 canonicalize；不存在时 canonicalize 最深的存在祖先，
/// 再逐段拼回剩余名称（保证监狱前缀判断在 `/var`→`/private/var` 这类系统链接下仍一致）。
fn canonical_partial(path: &Path) -> PathBuf {
    if let Ok(canonical) = fs::canonicalize(path) {
        return canonical;
    }
    let mut existing = path.to_path_buf();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else { break };
        tail.push(name.to_os_string());
        let Some(parent) = existing.parent() else { break };
        existing = parent.to_path_buf();
    }
    let mut base = fs::canonicalize(&existing).unwrap_or(existing);
    for part in tail.iter().rev() {
        base.push(part);
    }
    base
}

/// 从 JSON 控制帧中尽力取出 req_id（解析失败/缺字段返回 None），
/// 供错误回复关联观看端 pending RPC；不参与正常请求解析。
fn extract_req_id(data: &[u8]) -> Option<u64> {
    serde_json::from_slice::<serde_json::Value>(data)
        .ok()
        .and_then(|value| value.get("req_id").and_then(|id| id.as_u64()))
}

fn open_in_file_manager(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let program = "open";
    #[cfg(target_os = "windows")]
    let program = "explorer";
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let program = "xdg-open";
    Command::new(program)
        .arg(path)
        .status()
        .map(|_| ())
        .map_err(|error| format!("无法打开文件管理器: {error}"))
}

impl FileSession {
    pub(super) fn new(default_dir: Option<PathBuf>, enabled: bool) -> Self {
        // 监狱只包含指定的共享目录（默认接收目录）。此前这里把整个用户主目录加入 roots，
        // 导致开关一开即暴露整个 home；现在共享目录之外的一切路径（含主目录）都会被拒。
        let roots = default_dir
            .as_ref()
            .map(|dir| vec![canonical_partial(dir)])
            .unwrap_or_default();
        Self { enabled, default_dir, roots, upload: None, download: None }
    }

    /// 把观看端给出的路径（空串=默认目录，相对路径相对共享根）解析为监狱内的规范绝对路径。
    fn resolve(&self, input: &str) -> Result<PathBuf, String> {
        let trimmed = input.trim();
        let raw = if trimmed.is_empty() {
            self.default_dir
                .clone()
                .ok_or_else(|| "被控端未开启文件接收".to_string())?
        } else {
            let path = PathBuf::from(trimmed);
            if path.is_absolute() {
                path
            } else {
                self.roots
                    .first()
                    .ok_or_else(|| "路径超出允许访问的目录范围".to_string())?
                    .join(path)
            }
        };
        let resolved = canonical_partial(&normalize_lexical(&raw));
        if self.roots.iter().any(|root| resolved.starts_with(root)) {
            Ok(resolved)
        } else {
            Err("路径超出允许访问的目录范围".to_string())
        }
    }

    pub(super) fn handle(&mut self, binary: bool, data: &[u8]) -> Vec<FileOutbound> {
        match self.process(binary, data) {
            Ok(outbound) => outbound,
            Err(message) => {
                // 与旧实现一致：任何协议/IO 错误都中止当前传输任务（Drop 清理临时文件）。
                self.upload = None;
                self.download = None;
                // JSON 控制请求（ListDir/MkDir/BeginUpload/...）的拒绝/IO 错误必须带回原
                // req_id：观看端按 req_id 关联 pending RPC，若回 req_id=0 只能等 20s 超时，
                // 总开关关闭与路径越权等即时拒绝也无法快速提示。二进制分块没有 req_id，
                // 仍走全局 error（观看端据此 reject ackWaiter）。
                let reply = if binary {
                    FileReply::error(message)
                } else if let Some(req_id) = extract_req_id(data) {
                    FileReply::error_for(req_id, message)
                } else {
                    FileReply::error(message)
                };
                vec![FileOutbound::Json(reply)]
            }
        }
    }

    fn process(&mut self, binary: bool, data: &[u8]) -> Result<Vec<FileOutbound>, String> {
        // 总开关关闭：拒绝一切操作（包括显式绝对/相对路径的浏览、下载、上传与建目录），
        // 不能只门控空路径默认目录——主目录监狱本身不构成用户授权。
        if !self.enabled {
            return Err("被控端未允许远程文件管理与传输".into());
        }
        if binary {
            let upload = self.upload.as_mut().ok_or_else(|| "尚未开始上传".to_string())?;
            if data.is_empty() || data.len() > FILE_CHUNK_BYTES {
                return Err("分块大小无效".into());
            }
            if upload.received + data.len() as u64 > upload.size {
                return Err("文件大小超出声明".into());
            }
            upload
                .file
                .as_mut()
                .ok_or_else(|| "文件已关闭".to_string())?
                .write_all(data)
                .map_err(|_| "写入文件失败".to_string())?;
            upload.hash.update(data);
            upload.received += data.len() as u64;
            return Ok(vec![FileOutbound::Json(FileReply::Ack { received: upload.received })]);
        }

        if data.len() > 8192 {
            return Err("请求过大".into());
        }
        let request: FileRequest =
            serde_json::from_slice(data).map_err(|_| "请求格式无效".to_string())?;
        match request {
            FileRequest::ListDir { req_id, path } => Ok(vec![FileOutbound::Json(self.list_dir(req_id, &path)?)]),
            FileRequest::MkDir { req_id, parent, name } => {
                if !valid_file_name(&name) {
                    return Err("文件夹名称无效".into());
                }
                let parent = self.resolve(&parent)?;
                if !parent.is_dir() {
                    return Err("父目录不存在".into());
                }
                let target = parent.join(&name);
                fs::create_dir_all(&target).map_err(|_| "创建文件夹失败，可能存在同名文件或权限不足".to_string())?;
                Ok(vec![FileOutbound::Json(FileReply::OperationOk {
                    req_id,
                    path: Some(target.to_string_lossy().into_owned()),
                })])
            }
            FileRequest::RevealPath { req_id, path } => {
                let target = self.resolve(&path)?;
                if !target.is_dir() {
                    return Err("目标不是文件夹".into());
                }
                open_in_file_manager(&target)?;
                Ok(vec![FileOutbound::Json(FileReply::OperationOk {
                    req_id,
                    path: Some(target.to_string_lossy().into_owned()),
                })])
            }
            FileRequest::BeginUpload { req_id, parent, name, size, sha256, overwrite } => {
                if self.upload.is_some() || self.download.is_some() {
                    return Err("已有文件正在传输".into());
                }
                if !valid_file_name(&name) || size > MAX_FILE_BYTES || sha256.len() != 64
                    || !sha256.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err("文件信息无效".into());
                }
                let directory = self.resolve(&parent)?;
                if !directory.is_dir() {
                    return Err("保存目录不存在".into());
                }
                let destination = directory.join(&name);
                if destination.exists() {
                    if destination.is_dir() {
                        return Err("同名文件夹已存在".into());
                    }
                    if !overwrite {
                        return Ok(vec![FileOutbound::Json(FileReply::error_code(
                            req_id,
                            "目标文件已存在",
                            "exists",
                        ))]);
                    }
                }
                let temporary =
                    directory.join(format!(".rpdesk-{}.part", uuid::Uuid::new_v4()));
                let file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&temporary)
                    .map_err(|_| "无法创建临时文件".to_string())?;
                self.upload = Some(Upload {
                    file: Some(file),
                    temporary,
                    destination,
                    expected_hash: sha256.to_ascii_lowercase(),
                    size,
                    received: 0,
                    hash: Sha256::new(),
                });
                // 握手成功用 OperationOk 终结前端的 begin_upload 请求；后续数据块才用 Ack 流控。
                Ok(vec![FileOutbound::Json(FileReply::OperationOk { req_id, path: None })])
            }
            FileRequest::EndUpload { req_id } => {
                // 单任务模型：EndUpload 的 req_id 由观看端重新分配，直接终结当前上传并用该 id 回复。
                let upload = self.upload.take().ok_or_else(|| "尚未开始上传".to_string())?;
                self.finish_upload(req_id, upload)
            }
            FileRequest::CancelTransfer { req_id } => {
                self.upload = None;
                self.download = None;
                Ok(vec![FileOutbound::Json(FileReply::OperationOk { req_id, path: None })])
            }
            FileRequest::BeginDownload { req_id, path } => {
                if self.upload.is_some() || self.download.is_some() {
                    return Err("已有文件正在传输".into());
                }
                let target = self.resolve(&path)?;
                if !target.is_file() {
                    return Err("文件不存在".into());
                }
                let metadata = fs::metadata(&target).map_err(|_| "无法读取文件信息".to_string())?;
                let size = metadata.len();
                if size > MAX_FILE_BYTES {
                    return Err("文件超过大小上限".into());
                }
                let file = File::open(&target).map_err(|error| {
                    if error.kind() == std::io::ErrorKind::PermissionDenied {
                        "没有读取权限，可在被控端系统设置的隐私与安全性中授予文件访问权限".to_string()
                    } else {
                        "无法打开文件".to_string()
                    }
                })?;
                let name = target
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "download".to_string());
                self.download = Some(Download {
                    req_id,
                    file,
                    size,
                    sent: 0,
                    hash: Sha256::new(),
                });
                let mut outbound = vec![FileOutbound::Json(FileReply::DownloadStarted {
                    req_id,
                    name,
                    size,
                })];
                outbound.extend(self.pump_download()?);
                Ok(outbound)
            }
            FileRequest::Ack { received } => {
                // 下载方向的停等流控：观看端落盘后按累计字节确认，严格匹配才发下一块。
                let download = self.download.as_mut().ok_or_else(|| "没有进行中的下载".to_string())?;
                if received < download.sent {
                    return Ok(Vec::new()); // 重复 ACK，忽略。
                }
                if received != download.sent {
                    return Err("下载确认进度异常".into());
                }
                self.pump_download()
            }
        }
    }

    fn finish_upload(&self, req_id: u64, mut upload: Upload) -> Result<Vec<FileOutbound>, String> {
        let digest = hex::encode(upload.hash.clone().finalize());
        if upload.received != upload.size || digest != upload.expected_hash {
            return Err("文件大小或校验值不匹配".into());
        }
        upload
            .file
            .take()
            .ok_or_else(|| "文件已关闭".to_string())?
            .sync_all()
            .map_err(|_| "保存文件失败".to_string())?;
        // 同目录 rename 发布：Unix 可原子覆盖；Windows 目标存在时先删除（BeginUpload 已获覆盖确认）。
        if upload.destination.exists() {
            #[cfg(windows)]
            fs::remove_file(&upload.destination).map_err(|_| "无法替换已存在的目标文件".to_string())?;
        }
        fs::rename(&upload.temporary, &upload.destination)
            .map_err(|_| "无法保存文件，目标可能被占用".to_string())?;
        Ok(vec![FileOutbound::Json(FileReply::OperationOk {
            req_id,
            path: Some(upload.destination.to_string_lossy().into_owned()),
        })])
    }

    /// 读取下载文件的下一块并计入哈希；EOF 时移除任务并发出 DownloadCompleted。
    fn pump_download(&mut self) -> Result<Vec<FileOutbound>, String> {
        let download = self.download.as_mut().ok_or_else(|| "下载任务不存在".to_string())?;
        let mut buffer = vec![0u8; FILE_CHUNK_BYTES];
        let read = download.file.read(&mut buffer).map_err(|_| "读取文件失败".to_string())?;
        if read == 0 {
            let download = self.download.take().unwrap();
            if download.sent != download.size {
                return Err("下载文件大小不一致".into());
            }
            let sha256 = hex::encode(download.hash.finalize());
            return Ok(vec![FileOutbound::Json(FileReply::DownloadCompleted {
                req_id: download.req_id,
                sha256,
            })]);
        }
        buffer.truncate(read);
        download.hash.update(&buffer);
        download.sent += read as u64;
        Ok(vec![FileOutbound::Chunk(buffer)])
    }

    fn list_dir(&self, req_id: u64, path: &str) -> Result<FileReply, String> {
        let directory = self.resolve(path)?;
        if !directory.is_dir() {
            return Err("目录不存在或不可访问".into());
        }
        let read_dir = fs::read_dir(&directory).map_err(|error| {
            if error.kind() == std::io::ErrorKind::PermissionDenied {
                "没有目录访问权限，可在被控端系统设置的隐私与安全性中授予文件访问权限".to_string()
            } else {
                "无法读取目录".to_string()
            }
        })?;
        let mut entries = Vec::new();
        for item in read_dir.flatten() {
            let entry_path = item.path();
            let metadata = match item.metadata() {
                Ok(metadata) => metadata,
                Err(_) => continue, // 单个条目（如失效链接）失败不影响整个列表。
            };
            let is_dir = metadata.is_dir();
            let modified_ms = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|duration| duration.as_millis() as u64);
            entries.push(FileEntry {
                name: item.file_name().to_string_lossy().into_owned(),
                path: entry_path.to_string_lossy().into_owned(),
                is_dir,
                size: if is_dir { 0 } else { metadata.len() },
                modified_ms,
            });
        }
        entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        let parent = directory.parent().and_then(|parent| {
            let parent = canonical_partial(parent);
            self.roots
                .iter()
                .any(|root| parent.starts_with(root))
                .then(|| parent.to_string_lossy().into_owned())
        });
        Ok(FileReply::DirListing {
            req_id,
            path: directory.to_string_lossy().into_owned(),
            parent,
            // home 字段语义为「共享根」：前端的主页按钮据此回到共享目录。
            home: self
                .roots
                .first()
                .map(|root| root.to_string_lossy().into_owned())
                .unwrap_or_default(),
            entries,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rd_protocol::file_transfer::FileRequest;

    fn json(request: &FileRequest) -> Vec<u8> {
        serde_json::to_vec(request).unwrap()
    }

    fn replies(session: &mut FileSession, request: FileRequest) -> Vec<FileReply> {
        session
            .handle(false, &json(&request))
            .into_iter()
            .filter_map(|outbound| match outbound {
                FileOutbound::Json(reply) => Some(reply),
                FileOutbound::Chunk(_) => None,
            })
            .collect()
    }

    fn only_reply(session: &mut FileSession, request: FileRequest) -> FileReply {
        let mut all = replies(session, request);
        assert_eq!(all.len(), 1);
        all.pop().unwrap()
    }

    #[test]
    fn rejects_unsafe_names_and_disabled_receive() {
        for name in ["../secret", "a/b", "a\\b", "CON.txt", "LPT1", ".hidden", "a:", "name."] {
            assert!(!valid_file_name(name), "{name}");
        }
        assert!(valid_file_name("报告.txt"));
        // 总开关关闭：即使不带默认目录，空路径与显式主目录路径都必须被拒，
        // 且错误必须带回原 req_id（观看端才能立即结束 pending RPC，而非等超时）。
        let mut session = FileSession::new(None, false);
        match only_reply(&mut session, FileRequest::ListDir { req_id: 1, path: String::new() }) {
            FileReply::Error { req_id, message, .. } => {
                assert_eq!(req_id, 1);
                assert!(message.contains("未允许"));
            }
            other => panic!("expected error, got {other:?}"),
        }
        match only_reply(&mut session, FileRequest::ListDir { req_id: 2, path: home_root().to_string_lossy().into_owned() }) {
            FileReply::Error { req_id, message, .. } => {
                assert_eq!(req_id, 2);
                assert!(message.contains("未允许"));
            }
            other => panic!("expected error, got {other:?}"),
        }
    }

    #[test]
    fn disabled_switch_blocks_every_operation_even_with_explicit_existing_paths() {
        let dir = std::env::temp_dir().join(format!("rpdesk-disabled-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("secret.txt");
        fs::write(&file, b"sensitive").unwrap();
        // 即使传入了有效默认目录，enabled=false 也必须整体拒绝（开关是总门控，而非仅默认目录门控）。
        let mut session = FileSession::new(Some(dir.clone()), false);

        let list = only_reply(&mut session, FileRequest::ListDir {
            req_id: 1, path: dir.to_string_lossy().into_owned(),
        });
        assert!(matches!(list, FileReply::Error { req_id: 1, .. }));

        let download = only_reply(&mut session, FileRequest::BeginDownload {
            req_id: 2, path: file.to_string_lossy().into_owned(),
        });
        assert!(matches!(download, FileReply::Error { req_id: 2, .. }));

        let mkdir = only_reply(&mut session, FileRequest::MkDir {
            req_id: 3, parent: dir.to_string_lossy().into_owned(), name: "sub".into(),
        });
        assert!(matches!(mkdir, FileReply::Error { req_id: 3, .. }));

        let upload = only_reply(&mut session, FileRequest::BeginUpload {
            req_id: 4,
            parent: dir.to_string_lossy().into_owned(),
            name: "evil.txt".into(),
            size: 1,
            sha256: "0".repeat(64),
            overwrite: false,
        });
        assert!(matches!(upload, FileReply::Error { req_id: 4, .. }));

        // 拒绝不能产生任何文件系统副作用。
        assert!(!dir.join("sub").exists());
        assert!(!dir.join("evil.txt").exists());
        assert!(fs::read_dir(&dir).unwrap().count() == 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn path_jail_blocks_traversal_and_outside_absolute_paths() {
        let dir = std::env::temp_dir().join(format!("rpdesk-jail-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(dir.join("inside")).unwrap();
        let session = FileSession::new(Some(dir.clone()), true);
        assert!(session.resolve("inside").is_ok());
        assert!(session.resolve("inside/../../").is_err());
        assert!(session.resolve("/etc").is_err());
        assert!(session.resolve("../../etc/passwd").is_err());
        // 默认目录本身（可能位于 home 外的临时目录）始终可用。
        assert!(session.resolve("").is_ok());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn shared_root_replaces_home_in_jail() {
        // 指定共享目录后监狱只含该目录：真实存在的主目录与其他目录都必须被拒，
        // 浏览（parent 链）、下载与上传均无法越出共享目录。
        let shared = std::env::temp_dir().join(format!("rpdesk-shared-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&shared).unwrap();
        let outside = std::env::temp_dir().join(format!("rpdesk-outside-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"sensitive").unwrap();

        let mut session = FileSession::new(Some(shared.clone()), true);
        assert!(session.resolve("").is_ok());
        assert!(session.resolve(outside.to_string_lossy().as_ref()).is_err());
        assert!(session.resolve(home_root().to_string_lossy().as_ref()).is_err());

        let download = only_reply(&mut session, FileRequest::BeginDownload {
            req_id: 1,
            path: outside.join("secret.txt").to_string_lossy().into_owned(),
        });
        assert!(matches!(download, FileReply::Error { req_id: 1, .. }));
        let upload = only_reply(&mut session, FileRequest::BeginUpload {
            req_id: 2,
            parent: outside.to_string_lossy().into_owned(),
            name: "evil.txt".into(),
            size: 1,
            sha256: "0".repeat(64),
            overwrite: false,
        });
        assert!(matches!(upload, FileReply::Error { req_id: 2, .. }));
        assert!(!outside.join("evil.txt").exists());

        // 列举共享根时 parent 必须为 None（无法继续向上），home 字段指向共享根。
        match only_reply(&mut session, FileRequest::ListDir {
            req_id: 3,
            path: shared.to_string_lossy().into_owned(),
        }) {
            FileReply::DirListing { parent, home, .. } => {
                assert!(parent.is_none());
                // home 指向共享根本身（canonical 前缀差异忽略）。
                let expected = canonical_partial(&shared).to_string_lossy().into_owned();
                assert!(home == expected || home.ends_with("rpdesk-shared-"), "home={home}");
            }
            other => panic!("unexpected reply: {other:?}"),
        }
        fs::remove_dir_all(&shared).unwrap();
        fs::remove_dir_all(&outside).unwrap();
    }

    #[test]
    fn lists_directories_first_and_sorted() {
        let dir = std::env::temp_dir().join(format!("rpdesk-list-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(dir.join("zeta-dir")).unwrap();
        fs::create_dir_all(dir.join("alpha-dir")).unwrap();
        fs::write(dir.join("b.txt"), b"b").unwrap();
        fs::write(dir.join("a.txt"), b"a").unwrap();
        let mut session = FileSession::new(Some(dir.clone()), true);
        match only_reply(&mut session, FileRequest::ListDir { req_id: 7, path: dir.to_string_lossy().into_owned() }) {
            FileReply::DirListing { req_id, path, entries, .. } => {
                assert_eq!(req_id, 7);
                assert!(path.ends_with("rpdesk-list-") || path.contains("rpdesk-list-"));
                let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
                assert_eq!(names, ["alpha-dir", "zeta-dir", "a.txt", "b.txt"]);
                assert!(entries[0].is_dir && entries[2].size == 1);
            }
            other => panic!("unexpected reply: {other:?}"),
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn uploads_to_named_directory_and_publishes() {
        let root = std::env::temp_dir().join(format!("rpdesk-up-{}", uuid::Uuid::new_v4()));
        let target_dir = root.join("incoming");
        fs::create_dir_all(&target_dir).unwrap();
        let data = b"hello world";
        let mut session = FileSession::new(Some(root.clone()), true);
        let begin = FileRequest::BeginUpload {
            req_id: 1,
            parent: target_dir.to_string_lossy().into_owned(),
            name: "hello.txt".into(),
            size: data.len() as u64,
            sha256: hex::encode(Sha256::digest(data)),
            overwrite: false,
        };
        assert!(matches!(only_reply(&mut session, begin), FileReply::OperationOk { req_id: 1, .. }));
        assert!(matches!(
            session.handle(true, data).as_slice(),
            [FileOutbound::Json(FileReply::Ack { received: 11 })]
        ));
        assert!(matches!(
            only_reply(&mut session, FileRequest::EndUpload { req_id: 1 }),
            FileReply::OperationOk { .. }
        ));
        assert_eq!(fs::read(target_dir.join("hello.txt")).unwrap(), data);
        // 重名且未确认覆盖 → exists 错误，不动现有文件。
        let begin_again = FileRequest::BeginUpload {
            req_id: 2,
            parent: target_dir.to_string_lossy().into_owned(),
            name: "hello.txt".into(),
            size: data.len() as u64,
            sha256: hex::encode(Sha256::digest(data)),
            overwrite: false,
        };
        assert!(matches!(
            only_reply(&mut session, begin_again),
            FileReply::Error { code: Some(code), .. } if code == "exists"
        ));
        // 覆盖确认后替换成功。
        let overwrite = FileRequest::BeginUpload {
            req_id: 3,
            parent: target_dir.to_string_lossy().into_owned(),
            name: "hello.txt".into(),
            size: 6,
            sha256: hex::encode(Sha256::digest(b"world!")),
            overwrite: true,
        };
        assert!(matches!(only_reply(&mut session, overwrite), FileReply::OperationOk { req_id: 3, .. }));
        session.handle(true, b"world!");
        assert!(matches!(
            only_reply(&mut session, FileRequest::EndUpload { req_id: 3 }),
            FileReply::OperationOk { .. }
        ));
        assert_eq!(fs::read(target_dir.join("hello.txt")).unwrap(), b"world!");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn download_round_trips_with_ack_flow_control() {
        let dir = std::env::temp_dir().join(format!("rpdesk-dl-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let payload = vec![7u8; FILE_CHUNK_BYTES * 2 + 123];
        let source = dir.join("big.bin");
        fs::write(&source, &payload).unwrap();
        let expected_hash = hex::encode(Sha256::digest(&payload));

        let mut session = FileSession::new(Some(dir.clone()), true);
        let start = session.handle(
            false,
            &json(&FileRequest::BeginDownload {
                req_id: 9,
                path: source.to_string_lossy().into_owned(),
            }),
        );
        // 第一拍：DownloadStarted + 第一个数据块。
        let mut got_started = false;
        let mut received: u64 = 0;
        let mut final_hash: Option<String> = None;
        for outbound in start {
            match outbound {
                FileOutbound::Json(FileReply::DownloadStarted { req_id, size, .. }) => {
                    assert_eq!(req_id, 9);
                    assert_eq!(size, payload.len() as u64);
                    got_started = true;
                }
                FileOutbound::Chunk(chunk) => {
                    received += chunk.len() as u64;
                    assert_eq!(chunk, &payload[..chunk.len()]);
                }
                other => panic!("unexpected: {other:?}"),
            }
        }
        assert!(got_started);
        // 按累计字节逐拍 ACK，驱动后续块直到 DownloadCompleted。
        let mut guard = 0;
        while final_hash.is_none() {
            guard += 1;
            assert!(guard < 100, "download loop did not converge");
            let outbound = session.handle(
                false,
                &json(&FileRequest::Ack { received }),
            );
            if outbound.is_empty() {
                continue;
            }
            for item in outbound {
                match item {
                    FileOutbound::Chunk(chunk) => {
                        let start = received as usize;
                        received += chunk.len() as u64;
                        assert_eq!(chunk, &payload[start..start + chunk.len()]);
                    }
                    FileOutbound::Json(FileReply::DownloadCompleted { sha256, .. }) => {
                        final_hash = Some(sha256);
                    }
                    other => panic!("unexpected: {other:?}"),
                }
            }
        }
        assert_eq!(received, payload.len() as u64);
        assert_eq!(final_hash.unwrap(), expected_hash);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cleans_up_on_hash_failure_and_cancel() {
        let dir = std::env::temp_dir().join(format!("rpdesk-clean-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let mut session = FileSession::new(Some(dir.clone()), true);
        let start = FileRequest::BeginUpload {
            req_id: 1,
            parent: dir.to_string_lossy().into_owned(),
            name: "a".into(),
            size: 1,
            sha256: "0".repeat(64),
            overwrite: false,
        };
        only_reply(&mut session, start);
        session.handle(true, b"x");
        assert!(matches!(
            only_reply(&mut session, FileRequest::EndUpload { req_id: 1 }),
            FileReply::Error { .. }
        ));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);

        only_reply(
            &mut session,
            FileRequest::BeginUpload {
                req_id: 2,
                parent: dir.to_string_lossy().into_owned(),
                name: "a".into(),
                size: 1,
                sha256: "0".repeat(64),
                overwrite: false,
            },
        );
        only_reply(&mut session, FileRequest::CancelTransfer { req_id: 2 });
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        fs::remove_dir_all(&dir).unwrap();
    }
}
