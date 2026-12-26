use serde::{Deserialize, Serialize};

pub const FILE_CHUNK_BYTES: usize = 32 * 1024;
pub const MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FileRequest {
    Start { name: String, size: u64, sha256: String },
    Finish,
    Cancel,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FileReply {
    Ack { received: u64 },
    Complete,
    Cancelled,
    Error { message: String },
}
