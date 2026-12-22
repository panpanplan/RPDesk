/// 浏览器 KeyboardEvent.code → Windows Virtual-Key 码。
pub fn browser_code_to_vk(code: &str) -> Option<u32> {
    if let Some(rest) = code.strip_prefix("Key") {
        let b = rest.as_bytes().first()?;
        if rest.len() == 1 && b.is_ascii_uppercase() {
            return Some(*b as u32); // 'A'..'Z' == VK 0x41..0x5A
        }
        return None;
    }
    if let Some(rest) = code.strip_prefix("Digit") {
        let b = rest.as_bytes().first()?;
        if rest.len() == 1 && b.is_ascii_digit() {
            return Some(*b as u32); // '0'..'9' == VK 0x30..0x39
        }
        return None;
    }
    if let Some(rest) = code.strip_prefix("F") {
        let n: u32 = rest.parse().ok()?;
        if (1..=12).contains(&n) {
            return Some(0x70 + n - 1);
        }
        return None;
    }
    Some(match code {
        "Enter" => 0x0D,
        "Escape" => 0x1B,
        "Backspace" => 0x08,
        "Tab" => 0x09,
        "Space" => 0x20,
        "CapsLock" => 0x14,
        "ArrowLeft" => 0x25,
        "ArrowUp" => 0x26,
        "ArrowRight" => 0x27,
        "ArrowDown" => 0x28,
        "ShiftLeft" => 0xA0,
        "ShiftRight" => 0xA1,
        "ControlLeft" => 0xA2,
        "ControlRight" => 0xA3,
        "AltLeft" => 0xA4,
        "AltRight" => 0xA5,
        "MetaLeft" => 0x5B,
        "MetaRight" => 0x5C,
        "Delete" => 0x2E,
        "Insert" => 0x2D,
        "Home" => 0x24,
        "End" => 0x23,
        "PageUp" => 0x21,
        "PageDown" => 0x22,
        "Minus" => 0xBD,
        "Equal" => 0xBB,
        "BracketLeft" => 0xDB,
        "BracketRight" => 0xDD,
        "Backslash" => 0xDC,
        "Semicolon" => 0xBA,
        "Quote" => 0xDE,
        "Comma" => 0xBC,
        "Period" => 0xBE,
        "Slash" => 0xBF,
        "Backquote" => 0xC0,
        _ => return None,
    })
}

/// 浏览器 KeyboardEvent.code → macOS 虚拟键码（Carbon Events.h kVK_*）。
pub fn browser_code_to_macos_keycode(code: &str) -> Option<u32> {
    if let Some(rest) = code.strip_prefix("Key") {
        if rest.len() != 1 {
            return None;
        }
        return Some(match rest {
            "A" => 0x00, "B" => 0x0B, "C" => 0x08, "D" => 0x02, "E" => 0x0E,
            "F" => 0x03, "G" => 0x05, "H" => 0x04, "I" => 0x22, "J" => 0x26,
            "K" => 0x28, "L" => 0x25, "M" => 0x2E, "N" => 0x2D, "O" => 0x1F,
            "P" => 0x23, "Q" => 0x0C, "R" => 0x0F, "S" => 0x01, "T" => 0x11,
            "U" => 0x20, "V" => 0x09, "W" => 0x0D, "X" => 0x07, "Y" => 0x10,
            "Z" => 0x06,
            _ => return None,
        });
    }
    if let Some(rest) = code.strip_prefix("Digit") {
        if rest.len() != 1 {
            return None;
        }
        return Some(match rest {
            "0" => 0x1D, "1" => 0x12, "2" => 0x13, "3" => 0x14, "4" => 0x15,
            "5" => 0x17, "6" => 0x16, "7" => 0x1A, "8" => 0x1C, "9" => 0x19,
            _ => return None,
        });
    }
    if let Some(rest) = code.strip_prefix("F") {
        let n: u32 = rest.parse().ok()?;
        return match n {
            1 => Some(0x7A), 2 => Some(0x78), 3 => Some(0x63), 4 => Some(0x76),
            5 => Some(0x60), 6 => Some(0x61), 7 => Some(0x62), 8 => Some(0x64),
            9 => Some(0x65), 10 => Some(0x6D), 11 => Some(0x67), 12 => Some(0x6F),
            _ => None,
        };
    }
    Some(match code {
        "Enter" => 0x24,
        "Escape" => 0x35,
        "Backspace" => 0x33,
        "Tab" => 0x30,
        "Space" => 0x31,
        "CapsLock" => 0x39,
        "ArrowLeft" => 0x7B,
        "ArrowUp" => 0x7E,
        "ArrowRight" => 0x7C,
        "ArrowDown" => 0x7D,
        "ShiftLeft" => 0x38,
        "ShiftRight" => 0x3C,
        "ControlLeft" => 0x3B,
        "ControlRight" => 0x3E,
        "AltLeft" => 0x3A,
        "AltRight" => 0x3D,
        "MetaLeft" => 0x37,
        "MetaRight" => 0x36,
        "Delete" => 0x75, // ForwardDelete
        "Home" => 0x73,
        "End" => 0x77,
        "PageUp" => 0x74,
        "PageDown" => 0x79,
        "Minus" => 0x1B,
        "Equal" => 0x18,
        "BracketLeft" => 0x21,
        "BracketRight" => 0x1E,
        "Backslash" => 0x2A,
        "Semicolon" => 0x29,
        "Quote" => 0x27,
        "Comma" => 0x2B,
        "Period" => 0x2F,
        "Slash" => 0x2C,
        "Backquote" => 0x32,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_and_digits_map_to_vk() {
        assert_eq!(browser_code_to_vk("KeyA"), Some(0x41));
        assert_eq!(browser_code_to_vk("KeyZ"), Some(0x5A));
        assert_eq!(browser_code_to_vk("Digit0"), Some(0x30));
        assert_eq!(browser_code_to_vk("Digit9"), Some(0x39));
    }

    #[test]
    fn special_keys_map_to_vk() {
        assert_eq!(browser_code_to_vk("Enter"), Some(0x0D));
        assert_eq!(browser_code_to_vk("Escape"), Some(0x1B));
        assert_eq!(browser_code_to_vk("ArrowLeft"), Some(0x25));
        assert_eq!(browser_code_to_vk("ShiftLeft"), Some(0xA0));
        assert_eq!(browser_code_to_vk("F1"), Some(0x70));
        assert_eq!(browser_code_to_vk("F12"), Some(0x7B));
    }

    #[test]
    fn unknown_code_returns_none() {
        assert_eq!(browser_code_to_vk("Nonexistent"), None);
        assert_eq!(browser_code_to_vk(""), None);
    }

    #[test]
    fn macos_table_covers_same_keys() {
        for code in ["KeyA", "Enter", "Escape", "Space", "ArrowUp", "MetaLeft", "F5"] {
            assert!(browser_code_to_vk(code).is_some(), "vk missing {code}");
            assert!(browser_code_to_macos_keycode(code).is_some(), "mac missing {code}");
        }
        assert_eq!(browser_code_to_macos_keycode("KeyA"), Some(0x00));
        assert_eq!(browser_code_to_macos_keycode("Enter"), Some(0x24));
    }
}