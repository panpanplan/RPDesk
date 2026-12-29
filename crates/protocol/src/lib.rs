use serde::{Deserialize, Serialize};

pub mod signaling;
pub mod file_transfer;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DisplayChoice {
    pub key: String,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

/// 被控端操作系统暴露的一种显示分辨率模式（不含缩放档位，按 WxH 去重）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DisplayMode {
    pub width: u32,
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh: Option<u32>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DisplayMessage {
    SelectDisplay { key: String },
    /// 请求被控端把当前屏幕切换到指定的 OS 显示模式（临时生效，不写持久配置）。
    SetDisplayMode { width: u32, height: u32 },
    DisplayState {
        displays: Vec<DisplayChoice>,
        selected: String,
        error: Option<String>,
        /// 当前选中显示器支持的系统分辨率；为空表示平台/权限不支持枚举。
        #[serde(default)]
        modes: Vec<DisplayMode>,
        /// 被控端是否开启「允许远程文件管理与双向传输」总开关；观看端据此启用文件入口。
        /// 缺失（旧被控端）按 false 反序列化，安全强制仍以被控端 FileSession 门控为准。
        #[serde(default)]
        file_transfer: bool,
    },
    /// 被控端能力通告：input 通道打开后立即发送一次，与「允许远程切换屏幕」
    /// 控制的 DisplayState 解耦——即使用户关闭屏幕切换，文件能力位仍能到达观看端。
    Capabilities {
        /// 被控端是否开启「允许远程文件管理与双向传输」总开关。
        file_transfer: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoQuality {
    Smooth,
    Balanced,
    High,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MediaCommand {
    Quality { quality: VideoQuality },
    /// 观看端静音/取消静音远程声音。被控端在静音期间跳过 Opus 编码与发送，
    /// 但继续排空采集缓冲，避免恢复时积压爆音。
    AudioMute { muted: bool },
}

/// Text clipboard messages sent over the authenticated session channel.
pub const MAX_CLIPBOARD_TEXT_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClipboardCommand {
    ClipboardText { text: String },
    RequestClipboard { request_id: u32 },
    ClipboardResponse { request_id: u32, text: String, can_write: bool },
    ClipboardError { request_id: u32, message: String },
    SetClipboard { request_id: u32, text: String },
    ClipboardWriteResult { request_id: u32, error: Option<String> },
}

pub fn valid_clipboard_text(text: &str) -> bool {
    !text.is_empty() && text.len() <= MAX_CLIPBOARD_TEXT_BYTES && !text.contains('\0')
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

/// 主控端发来的输入事件。坐标为 0~1 归一化值（相对远程屏幕）。
/// Key.code 使用浏览器 KeyboardEvent.code（如 "KeyA"、"Enter"）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InputEvent {
    MouseMove { x: f64, y: f64 },
    MouseButton { button: MouseButton, pressed: bool },
    MouseWheel { dx: f64, dy: f64 },
    Key { code: String, pressed: bool },
}

/// 归一化坐标 → 屏幕像素。钳制到 [0,1]，映射到 [0, w-1]/[0, h-1]。
pub fn map_to_screen(x: f64, y: f64, w: u32, h: u32) -> (i32, i32) {
    let cx = x.clamp(0.0, 1.0);
    let cy = y.clamp(0.0, 1.0);
    (
        (cx * (w.saturating_sub(1)) as f64).round() as i32,
        (cy * (h.saturating_sub(1)) as f64).round() as i32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_text_is_bounded_by_utf8_bytes() {
        assert!(valid_clipboard_text("你好"));
        assert!(!valid_clipboard_text(""));
        assert!(!valid_clipboard_text("a\0b"));
        assert!(!valid_clipboard_text(&"你".repeat(MAX_CLIPBOARD_TEXT_BYTES / 3 + 1)));
        assert!(valid_clipboard_text(&"a".repeat(MAX_CLIPBOARD_TEXT_BYTES)));
        let command: ClipboardCommand = serde_json::from_str(r#"{"type":"clipboard_text","text":"hello"}"#).unwrap();
        assert!(matches!(command, ClipboardCommand::ClipboardText { text } if text == "hello"));
    }

    #[test]
    fn input_event_json_roundtrip() {
        let events = vec![
            InputEvent::MouseMove { x: 0.5, y: 0.25 },
            InputEvent::MouseButton { button: MouseButton::Left, pressed: true },
            InputEvent::MouseWheel { dx: 0.0, dy: -120.0 },
            InputEvent::Key { code: "KeyA".into(), pressed: false },
        ];
        for ev in events {
            let json = serde_json::to_string(&ev).unwrap();
            let back: InputEvent = serde_json::from_str(&json).unwrap();
            assert_eq!(ev, back);
        }
    }

    #[test]
    fn mouse_move_serializes_with_type_tag() {
        let json = serde_json::to_string(&InputEvent::MouseMove { x: 0.5, y: 0.25 }).unwrap();
        assert!(json.contains(r#""type":"mouse_move""#));
    }

    #[test]
    fn map_center_and_corners() {
        assert_eq!(map_to_screen(0.0, 0.0, 1920, 1080), (0, 0));
        assert_eq!(map_to_screen(1.0, 1.0, 1920, 1080), (1919, 1079));
        assert_eq!(map_to_screen(0.5, 0.5, 1920, 1080), (960, 540));
    }

    #[test]
    fn map_clamps_out_of_range() {
        assert_eq!(map_to_screen(-0.5, 2.0, 100, 100), (0, 99));
    }

    #[test]
    fn display_mode_messages_use_snake_case_tag() {
        let json = serde_json::to_string(&DisplayMessage::SetDisplayMode { width: 1280, height: 720 }).unwrap();
        assert!(json.contains(r#""type":"set_display_mode""#), "{json}");
        assert!(json.contains(r#""width":1280"#));
        let back: DisplayMessage = serde_json::from_str(&json).unwrap();
        assert!(matches!(back, DisplayMessage::SetDisplayMode { width: 1280, height: 720 }));

        let state = DisplayMessage::DisplayState {
            displays: vec![],
            selected: "1".into(),
            error: None,
            modes: vec![DisplayMode { width: 1920, height: 1080, refresh: Some(60) }],
            file_transfer: true,
        };
        let value = serde_json::to_value(&state).unwrap();
        assert_eq!(value["type"], "display_state");
        assert_eq!(value["modes"][0]["width"], 1920);
        // 旧版本对端发来的 display_state 没有 modes 字段时仍可反序列化（默认空列表）。
        let legacy = serde_json::json!({
            "type": "display_state", "displays": [], "selected": "1", "error": null
        });
        let parsed: DisplayMessage = serde_json::from_value(legacy).unwrap();
        assert!(matches!(parsed, DisplayMessage::DisplayState { modes, .. } if modes.is_empty()));

        // 独立能力位消息：snake_case 标签且可往返。
        let caps = DisplayMessage::Capabilities { file_transfer: false };
        let json = serde_json::to_string(&caps).unwrap();
        assert_eq!(json, r#"{"type":"capabilities","file_transfer":false}"#);
        let back: DisplayMessage = serde_json::from_str(&json).unwrap();
        assert!(matches!(back, DisplayMessage::Capabilities { file_transfer: false }));
    }

    #[test]
    fn media_commands_use_snake_case_tag() {
        let mute = serde_json::to_string(&MediaCommand::AudioMute { muted: true }).unwrap();
        assert_eq!(mute, r#"{"type":"audio_mute","muted":true}"#);
        let back: MediaCommand = serde_json::from_str(&mute).unwrap();
        assert!(matches!(back, MediaCommand::AudioMute { muted: true }));

        let quality = serde_json::to_string(&MediaCommand::Quality { quality: VideoQuality::Balanced }).unwrap();
        assert!(quality.contains(r#""type":"quality""#), "{quality}");
        assert!(quality.contains(r#""quality":"balanced""#), "{quality}");
    }
}
