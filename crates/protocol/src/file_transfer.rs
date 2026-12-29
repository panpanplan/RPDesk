use serde::{Deserialize, Serialize};

/// 单个 DataChannel 消息块的最大载荷（字节）。
pub const FILE_CHUNK_BYTES: usize = 32 * 1024;
/// 单文件大小上限（16 GiB，u64 声明；流式分块传输，内存占用恒定）。
pub const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024 * 1024;

/// 目录条目。`path` 由被控端给出完整字符串，观看端原样回传，避免跨平台分隔符问题。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified_ms: Option<u64>,
}

/// files 通道上的 JSON 控制请求（观看端 → 被控端）。
///
/// 二进制帧语义按方向区分：观看端→被控端为上传分块，被控端→观看端为下载分块；
/// 同一时刻只允许一个传输任务，因此二进制帧不需要任务 ID。
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FileRequest {
    /// 列举目录；`path` 为空串表示被控端默认接收目录（received-files）。
    ListDir { req_id: u64, path: String },
    /// 在 `parent` 目录下新建名为 `name` 的文件夹（逐级创建，已存在视为成功）。
    MkDir { req_id: u64, parent: String, name: String },
    /// 在被控端系统文件管理器中打开目录。
    RevealPath { req_id: u64, path: String },
    /// 开始上传：`parent` 为目标目录（取自 DirListing.path），`name` 为裸文件名。
    BeginUpload {
        req_id: u64,
        parent: String,
        name: String,
        size: u64,
        sha256: String,
        overwrite: bool,
    },
    /// 上传分块全部发送完毕，请求校验并发布。
    EndUpload { req_id: u64 },
    /// 取消当前上传/下载任务。
    CancelTransfer { req_id: u64 },
    /// 请求下载被控端文件。
    BeginDownload { req_id: u64, path: String },
    /// 下载方向流控：观看端成功落盘累计 `received` 字节后确认，被控端再发下一块。
    Ack { received: u64 },
}

/// files 通道上的 JSON 控制回复（被控端 → 观看端）。
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FileReply {
    /// 目录列表。`parent` 为 None 表示已到共享根（监狱根）。
    /// `home` 为共享根路径（默认接收目录），前端主页按钮据此返回。
    DirListing {
        req_id: u64,
        path: String,
        parent: Option<String>,
        home: String,
        entries: Vec<FileEntry>,
    },
    /// 无载荷操作成功（建目录/打开目录/取消）。
    OperationOk { req_id: u64, path: Option<String> },
    /// 下载开始，随后被控端按停等 ACK 推送二进制块。
    DownloadStarted { req_id: u64, name: String, size: u64 },
    /// 下载结束并给出整文件 SHA-256（边发边算）。
    DownloadCompleted { req_id: u64, sha256: String },
    /// 上传/下载分块接收进度（累计字节数），兼作下载方向的流控确认。
    Ack { received: u64 },
    /// 失败；`req_id = 0` 表示传输级/解析级错误；`code = "exists"` 表示目标已存在，
    /// 观看端可在用户确认覆盖后带 overwrite 重试。
    Error { req_id: u64, message: String, code: Option<String> },
}

impl FileReply {
    pub fn error(message: impl Into<String>) -> Self {
        Self::Error { req_id: 0, message: message.into(), code: None }
    }

    pub fn error_for(req_id: u64, message: impl Into<String>) -> Self {
        Self::Error { req_id, message: message.into(), code: None }
    }

    pub fn error_code(req_id: u64, message: impl Into<String>, code: impl Into<String>) -> Self {
        Self::Error { req_id, message: message.into(), code: Some(code.into()) }
    }
}

/// 校验裸文件名（不含目录分隔符）：拒绝路径穿越、隐藏文件、Windows 非法字符与保留设备名。
/// 被控端与观看端本机命令共用同一套规则。
pub fn valid_file_name(name: &str) -> bool {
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
