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

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DisplayMessage {
    SelectDisplay { key: String },
    DisplayState { displays: Vec<DisplayChoice>, selected: String, error: Option<String> },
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
}
