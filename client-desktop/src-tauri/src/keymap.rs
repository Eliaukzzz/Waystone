//! Maps browser `KeyboardEvent.code` strings onto USB HID Usage IDs (page 0x07)
//! expected by `waystone_proto::input::InputEvent::Key`.

pub fn dom_code_to_hid(code: &str) -> Option<u32> {
    if let Some(ch) = code.strip_prefix("Key") {
        let mut chars = ch.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            if c.is_ascii_uppercase() {
                return Some(0x04 + (c as u32 - 'A' as u32));
            }
        }
    }
    if let Some(d) = code.strip_prefix("Digit") {
        let mut chars = d.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            return match c {
                '1'..='9' => Some(0x1e + (c as u32 - '1' as u32)),
                '0' => Some(0x27),
                _ => None,
            };
        }
    }
    if let Some(f) = code.strip_prefix('F') {
        if let Ok(n) = f.parse::<u32>() {
            if (1..=12).contains(&n) {
                return Some(0x3a + (n - 1));
            }
        }
    }
    Some(match code {
        "Enter" | "NumpadEnter" => 0x28,
        "Escape" => 0x29,
        "Backspace" => 0x2a,
        "Tab" => 0x2b,
        "Space" => 0x2c,
        "Minus" => 0x2d,
        "Equal" => 0x2e,
        "BracketLeft" => 0x2f,
        "BracketRight" => 0x30,
        "Backslash" => 0x31,
        "Semicolon" => 0x33,
        "Quote" => 0x34,
        "Backquote" => 0x35,
        "Comma" => 0x36,
        "Period" => 0x37,
        "Slash" => 0x38,
        "CapsLock" => 0x39,
        "PrintScreen" => 0x46,
        "ScrollLock" => 0x47,
        "Pause" => 0x48,
        "Insert" => 0x49,
        "Home" => 0x4a,
        "PageUp" => 0x4b,
        "Delete" => 0x4c,
        "End" => 0x4d,
        "PageDown" => 0x4e,
        "ArrowRight" => 0x4f,
        "ArrowLeft" => 0x50,
        "ArrowDown" => 0x51,
        "ArrowUp" => 0x52,
        "ControlLeft" => 0xe0,
        "ShiftLeft" => 0xe1,
        "AltLeft" => 0xe2,
        "MetaLeft" => 0xe3,
        "ControlRight" => 0xe4,
        "ShiftRight" => 0xe5,
        "AltRight" => 0xe6,
        "MetaRight" => 0xe7,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_common_dom_codes() {
        assert_eq!(dom_code_to_hid("KeyA"), Some(0x04));
        assert_eq!(dom_code_to_hid("KeyZ"), Some(0x1d));
        assert_eq!(dom_code_to_hid("Digit1"), Some(0x1e));
        assert_eq!(dom_code_to_hid("Digit0"), Some(0x27));
        assert_eq!(dom_code_to_hid("Enter"), Some(0x28));
        assert_eq!(dom_code_to_hid("F12"), Some(0x45));
        assert_eq!(dom_code_to_hid("MetaLeft"), Some(0xe3));
    }
}
