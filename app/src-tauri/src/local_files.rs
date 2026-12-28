//! 观看端本机文件能力：双栏面板左栏的目录浏览，以及远程下载分块落盘、本地上传分块读取。
//!
//! 二进制分块统一以 hex 字符串经 Tauri IPC 传递（32KB → 64KB），规避 raw IPC 的类型不确定性；
//! 本机侧不设目录监狱（用户对自己的机器拥有完全访问权），远程监狱由 rd-host 强制。

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use rd_protocol::file_transfer::{valid_file_name, FileEntry, FILE_CHUNK_BYTES, MAX_FILE_BYTES};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, State};

#[derive(Debug, Serialize)]
pub struct CommandError {
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<String>,
}

impl CommandError {
    fn plain(message: impl Into<String>) -> Self {
        Self { message: message.into(), code: None }
    }

    fn coded(message: impl Into<String>, code: impl Into<String>) -> Self {
        Self { message: message.into(), code: Some(code.into()) }
    }
}

impl From<String> for CommandError {
    fn from(message: String) -> Self {
        Self::plain(message)
    }
}

impl From<&str> for CommandError {
    fn from(message: &str) -> Self {
        Self::plain(message.to_string())
    }
}

/// 与线协议 DirListing 同构（去掉 req_id/type），前端双栏共用一套渲染类型。
#[derive(Debug, Serialize)]
pub struct LocalListing {
    pub path: String,
    pub parent: Option<String>,
    pub home: String,
    pub entries: Vec<FileEntry>,
}

#[derive(Debug, Serialize)]
pub struct ReadHandle {
    pub id: u64,
    pub size: u64,
}

struct ReadSession {
    file: File,
}

struct WriteSession {
    file: Option<File>,
    temporary: PathBuf,
    destination: PathBuf,
    hash: Sha256,
}

impl Drop for WriteSession {
    fn drop(&mut self) {
        drop(self.file.take());
        let _ = fs::remove_file(&self.temporary);
    }
}

#[derive(Default)]
pub struct LocalFileState {
    next_id: Mutex<u64>,
    reads: Mutex<HashMap<u64, ReadSession>>,
    writes: Mutex<HashMap<u64, WriteSession>>,
}

impl LocalFileState {
    pub fn new() -> Self {
        Self::default()
    }

    fn alloc_id(&self) -> u64 {
        let mut next = self.next_id.lock().unwrap();
        *next = next.saturating_add(1);
        *next
    }
}

fn home_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    if let Some(dir) = std::env::var_os("USERPROFILE") {
        return PathBuf::from(dir);
    }
    if let Some(dir) = std::env::var_os("HOME") {
        return PathBuf::from(dir);
    }
    std::env::temp_dir()
}

fn default_dir(app: &AppHandle) -> Result<PathBuf, CommandError> {
    let dir = crate::settings::file_receive_directory(app)?;
    fs::create_dir_all(&dir).map_err(|error| CommandError::plain(format!("无法创建接收目录: {error}")))?;
    Ok(dir)
}

fn open_in_file_manager(path: &Path) -> Result<(), CommandError> {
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
        .map_err(|error| CommandError::plain(format!("无法打开文件管理器: {error}")))
}

fn collect_entries(directory: &Path) -> Result<Vec<FileEntry>, CommandError> {
    let read_dir = fs::read_dir(directory).map_err(|error| {
        if error.kind() == std::io::ErrorKind::PermissionDenied {
            CommandError::plain("没有目录访问权限，请在系统设置的隐私与安全性中授予文件访问权限")
        } else {
            CommandError::plain("无法读取目录")
        }
    })?;
    let mut entries = Vec::new();
    for item in read_dir.flatten() {
        let entry_path = item.path();
        let Ok(metadata) = item.metadata() else { continue };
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
    Ok(entries)
}

/* ---------------- 目录浏览 ---------------- */

#[tauri::command]
pub fn local_list_dir(app: AppHandle, path: String) -> Result<LocalListing, CommandError> {
    let directory = if path.trim().is_empty() {
        default_dir(&app)?
    } else {
        PathBuf::from(path.trim())
    };
    let directory = fs::canonicalize(&directory)
        .map_err(|_| CommandError::plain("目录不存在或不可访问"))?;
    if !directory.is_dir() {
        return Err(CommandError::plain("目标不是文件夹"));
    }
    let entries = collect_entries(&directory)?;
    let parent = directory.parent().map(|p| p.to_string_lossy().into_owned());
    Ok(LocalListing {
        path: directory.to_string_lossy().into_owned(),
        parent,
        home: home_dir().to_string_lossy().into_owned(),
        entries,
    })
}

#[tauri::command]
pub fn local_mkdir(parent: String, name: String) -> Result<String, CommandError> {
    if !valid_file_name(&name) {
        return Err(CommandError::plain("文件夹名称无效"));
    }
    let parent = PathBuf::from(&parent);
    if !parent.is_dir() {
        return Err(CommandError::plain("父目录不存在"));
    }
    let target = parent.join(&name);
    fs::create_dir_all(&target)
        .map_err(|_| CommandError::plain("创建文件夹失败，可能存在同名文件或权限不足"))?;
    Ok(target.to_string_lossy().into_owned())
}

#[tauri::command]
pub fn local_reveal(app: AppHandle, path: Option<String>) -> Result<(), CommandError> {
    let target = match path {
        Some(value) if !value.trim().is_empty() => PathBuf::from(value),
        _ => default_dir(&app)?,
    };
    if !target.is_dir() {
        return Err(CommandError::plain("目标不是文件夹"));
    }
    open_in_file_manager(&target)
}

/* ---------------- 上传：本机文件分块读取 ---------------- */

/// 上传前全量流式计算 SHA-256（顺序读，不把文件载入内存）。
#[tauri::command]
pub async fn local_hash_file(path: String) -> Result<String, CommandError> {
    let join = tauri::async_runtime::spawn_blocking(move || -> Result<String, CommandError> {
        let mut file = File::open(PathBuf::from(&path))
            .map_err(|error| CommandError::plain(format!("无法打开文件: {error}")))?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let read = file
                .read(&mut buffer)
                .map_err(|error| CommandError::plain(format!("读取文件失败: {error}")))?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
        }
        Ok(hex::encode(hasher.finalize()))
    })
    .await;
    match join {
        Ok(result) => result,
        Err(error) => Err(CommandError::plain(format!("校验任务失败: {error}"))),
    }
}

#[tauri::command]
pub fn local_open_read(
    state: State<'_, LocalFileState>,
    path: String,
) -> Result<ReadHandle, CommandError> {
    let path = PathBuf::from(&path);
    let metadata = fs::metadata(&path).map_err(|_| CommandError::plain("无法读取文件信息"))?;
    if !metadata.is_file() {
        return Err(CommandError::plain("目标不是文件"));
    }
    if metadata.len() > MAX_FILE_BYTES {
        return Err(CommandError::plain("文件超过大小上限"));
    }
    let file = File::open(&path).map_err(|_| CommandError::plain("无法打开文件"))?;
    let id = state.alloc_id();
    state.reads.lock().unwrap().insert(id, ReadSession { file });
    Ok(ReadHandle { id, size: metadata.len() })
}

#[tauri::command]
pub fn local_read_chunk(state: State<'_, LocalFileState>, id: u64) -> Result<String, CommandError> {
    let mut reads = state.reads.lock().unwrap();
    let session = reads.get_mut(&id).ok_or_else(|| CommandError::plain("读取会话不存在"))?;
    let mut buffer = vec![0u8; FILE_CHUNK_BYTES];
    let read = session
        .file
        .read(&mut buffer)
        .map_err(|_| CommandError::plain("读取文件失败"))?;
    Ok(hex::encode(&buffer[..read]))
}

#[tauri::command]
pub fn local_close_read(state: State<'_, LocalFileState>, id: u64) -> Result<(), CommandError> {
    state.reads.lock().unwrap().remove(&id);
    Ok(())
}

/* ---------------- 下载：分块落盘 ---------------- */

#[tauri::command]
pub fn local_open_write(
    state: State<'_, LocalFileState>,
    parent: String,
    name: String,
    overwrite: bool,
) -> Result<u64, CommandError> {
    if !valid_file_name(&name) {
        return Err(CommandError::plain("文件名无效"));
    }
    let parent = PathBuf::from(&parent);
    if !parent.is_dir() {
        return Err(CommandError::plain("保存目录不存在"));
    }
    let destination = parent.join(&name);
    if destination.exists() {
        if destination.is_dir() {
            return Err(CommandError::plain("同名文件夹已存在"));
        }
        if !overwrite {
            return Err(CommandError::coded("目标文件已存在", "exists"));
        }
    }
    let temporary = parent.join(format!(".rpdesk-{}.part", uuid::Uuid::new_v4()));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|_| CommandError::plain("无法创建临时文件"))?;
    let id = state.alloc_id();
    state.writes.lock().unwrap().insert(
        id,
        WriteSession { file: Some(file), temporary, destination, hash: Sha256::new() },
    );
    Ok(id)
}

#[tauri::command]
pub fn local_write_chunk(
    state: State<'_, LocalFileState>,
    id: u64,
    data_hex: String,
) -> Result<(), CommandError> {
    let bytes = hex::decode(data_hex).map_err(|_| CommandError::plain("分块编码无效"))?;
    if bytes.is_empty() || bytes.len() > FILE_CHUNK_BYTES {
        return Err(CommandError::plain("分块大小无效"));
    }
    let mut writes = state.writes.lock().unwrap();
    let session = writes.get_mut(&id).ok_or_else(|| CommandError::plain("写入会话不存在"))?;
    session
        .file
        .as_mut()
        .ok_or_else(|| CommandError::plain("文件已关闭"))?
        .write_all(&bytes)
        .map_err(|_| CommandError::plain("写入文件失败"))?;
    session.hash.update(&bytes);
    Ok(())
}

#[tauri::command]
pub fn local_finish_write(
    state: State<'_, LocalFileState>,
    id: u64,
    expected_sha256: String,
) -> Result<String, CommandError> {
    let mut session = state
        .writes
        .lock()
        .unwrap()
        .remove(&id)
        .ok_or_else(|| CommandError::plain("写入会话不存在"))?;
    let digest = hex::encode(session.hash.clone().finalize());
    if digest != expected_sha256.trim().to_ascii_lowercase() {
        return Err(CommandError::plain("文件校验值不匹配"));
    }
    session
        .file
        .take()
        .ok_or_else(|| CommandError::plain("文件已关闭"))?
        .sync_all()
        .map_err(|_| CommandError::plain("保存文件失败"))?;
    if session.destination.exists() {
        #[cfg(windows)]
        fs::remove_file(&session.destination)
            .map_err(|_| CommandError::plain("无法替换已存在的目标文件"))?;
    }
    fs::rename(&session.temporary, &session.destination)
        .map_err(|_| CommandError::plain("无法保存文件，目标可能被占用"))?;
    Ok(session.destination.to_string_lossy().into_owned())
}

#[tauri::command]
pub fn local_cancel_write(state: State<'_, LocalFileState>, id: u64) -> Result<(), CommandError> {
    state.writes.lock().unwrap().remove(&id);
    Ok(())
}
