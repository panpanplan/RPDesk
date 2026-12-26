//! Plain-text system clipboard access.

pub fn read_text() -> Result<String, String> {
    let text = read_optional_text()?.ok_or("剪贴板为空")?;
    Ok(text)
}

pub fn read_optional_text() -> Result<Option<String>, String> {
    let mut clipboard = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    let text = match clipboard.get_text() {
        Ok(text) if text.is_empty() => return Ok(None),
        Ok(text) => text,
        Err(arboard::Error::ContentNotAvailable) => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    if !rd_protocol::valid_clipboard_text(&text) {
        return Err("剪贴板为空或超过 8 KiB".into());
    }
    Ok(Some(text))
}

pub fn write_text(text: String) -> Result<(), String> {
    if !rd_protocol::valid_clipboard_text(&text) {
        return Err("剪贴板文本无效或超过 8 KiB".into());
    }
    arboard::Clipboard::new().map_err(|e| e.to_string())?
        .set_text(text).map_err(|e| e.to_string())
}
