use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, VK_0, VK_9, VK_A, VK_BACK, VK_DELETE, VK_DOWN,
    VK_END, VK_ESCAPE, VK_F1, VK_F12, VK_HOME, VK_INSERT, VK_LEFT, VK_NEXT, VK_NUMPAD0,
    VK_NUMPAD9, VK_OEM_1, VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5, VK_OEM_6, VK_OEM_7,
    VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_PAUSE, VK_PRIOR, VK_RETURN,
    VK_RIGHT, VK_SCROLL, VK_SPACE, VK_TAB, VK_UP,
};

pub fn is_standalone_allowed_key(key: egui::Key) -> bool {
    matches!(
        key,
        egui::Key::F1
            | egui::Key::F2
            | egui::Key::F3
            | egui::Key::F4
            | egui::Key::F5
            | egui::Key::F6
            | egui::Key::F7
            | egui::Key::F8
            | egui::Key::F9
            | egui::Key::F10
            | egui::Key::F11
            | egui::Key::F12
            | egui::Key::Insert
    )
}

pub fn format_hotkey(mods: egui::Modifiers, key: egui::Key) -> String {
    let mut parts = Vec::new();
    if mods.ctrl {
        parts.push("Ctrl".to_string());
    }
    if mods.alt {
        parts.push("Alt".to_string());
    }
    if mods.shift {
        parts.push("Shift".to_string());
    }
    if mods.mac_cmd || mods.command && !mods.ctrl {
        parts.push("Win".to_string());
    }
    parts.push(format_egui_key_name(key));
    parts.join("+")
}

fn format_egui_key_name(key: egui::Key) -> String {
    use egui::Key;
    match key {
        Key::Num0 => "0".into(),
        Key::Num1 => "1".into(),
        Key::Num2 => "2".into(),
        Key::Num3 => "3".into(),
        Key::Num4 => "4".into(),
        Key::Num5 => "5".into(),
        Key::Num6 => "6".into(),
        Key::Num7 => "7".into(),
        Key::Num8 => "8".into(),
        Key::Num9 => "9".into(),
        Key::Backtick => "`".into(),
        Key::Minus => "-".into(),
        Key::Equals => "=".into(),
        Key::OpenBracket => "[".into(),
        Key::CloseBracket => "]".into(),
        Key::Backslash => "\\".into(),
        Key::Semicolon => ";".into(),
        Key::Quote => "'".into(),
        Key::Comma => ",".into(),
        Key::Period => ".".into(),
        Key::Slash => "/".into(),
        Key::PageUp => "PageUp".into(),
        Key::PageDown => "PageDown".into(),
        Key::ArrowUp => "Up".into(),
        Key::ArrowDown => "Down".into(),
        Key::ArrowLeft => "Left".into(),
        Key::ArrowRight => "Right".into(),
        _ => format!("{:?}", key),
    }
}

pub fn try_parse_hotkey(hotkey_text: &str) -> Option<(u32, u32)> {
    let trimmed = hotkey_text.trim();
    if trimmed.is_empty() {
        return None;
    }

    let tokens: Vec<&str> = trimmed
        .split('+')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if tokens.is_empty() {
        return None;
    }

    let mut modifiers = 0u32;
    for &tok in &tokens[..tokens.len() - 1] {
        match tok.to_uppercase().as_str() {
            "CTRL" | "CONTROL" => modifiers |= MOD_CONTROL,
            "ALT" => modifiers |= MOD_ALT,
            "SHIFT" => modifiers |= MOD_SHIFT,
            "WIN" | "WINDOWS" => modifiers |= MOD_WIN,
            _ => return None,
        }
    }

    let vk = try_parse_key_token(tokens[tokens.len() - 1])?;
    Some((modifiers, vk))
}

fn try_parse_key_token(token: &str) -> Option<u32> {
    if token.len() == 1 {
        let ch = token.chars().next()?;
        if ch.is_ascii_digit() {
            return Some(VK_0 as u32 + (ch as u32 - '0' as u32));
        }
        if ch.is_ascii_alphabetic() {
            let up = ch.to_ascii_uppercase();
            return Some(VK_A as u32 + (up as u32 - 'A' as u32));
        }
    }

    match token {
        "`" => return Some(VK_OEM_3 as u32),
        "-" => return Some(VK_OEM_MINUS as u32),
        "=" => return Some(VK_OEM_PLUS as u32),
        "[" => return Some(VK_OEM_4 as u32),
        "]" => return Some(VK_OEM_6 as u32),
        "\\" => return Some(VK_OEM_5 as u32),
        ";" => return Some(VK_OEM_1 as u32),
        "'" => return Some(VK_OEM_7 as u32),
        "," => return Some(VK_OEM_COMMA as u32),
        "." => return Some(VK_OEM_PERIOD as u32),
        "/" => return Some(VK_OEM_2 as u32),
        _ => {}
    }

    let upper = token.to_uppercase();
    if let Some(rest) = upper.strip_prefix('F') {
        if let Ok(n) = rest.parse::<u32>() {
            if (1..=12).contains(&n) {
                return Some(VK_F1 as u32 + (n - 1));
            }
        }
    }
    if let Some(rest) = upper.strip_prefix("NUMPAD") {
        if let Ok(n) = rest.parse::<u32>() {
            if n <= 9 {
                return Some(VK_NUMPAD0 as u32 + n);
            }
        }
    }

    let vk = match upper.as_str() {
        "PAUSE" => VK_PAUSE as u32,
        "INSERT" => VK_INSERT as u32,
        "DELETE" => VK_DELETE as u32,
        "HOME" => VK_HOME as u32,
        "END" => VK_END as u32,
        "PAGEUP" | "PRIOR" => VK_PRIOR as u32,
        "PAGEDOWN" | "NEXT" => VK_NEXT as u32,
        "SCROLL" => VK_SCROLL as u32,
        "SPACE" => VK_SPACE as u32,
        "ENTER" | "RETURN" => VK_RETURN as u32,
        "TAB" => VK_TAB as u32,
        "BACK" | "BACKSPACE" => VK_BACK as u32,
        "ESCAPE" | "ESC" => VK_ESCAPE as u32,
        "UP" => VK_UP as u32,
        "DOWN" => VK_DOWN as u32,
        "LEFT" => VK_LEFT as u32,
        "RIGHT" => VK_RIGHT as u32,
        _ => {
            if upper.starts_with('D') && upper.len() == 2 {
                let d = upper.as_bytes()[1];
                if d.is_ascii_digit() && d <= b'9' {
                    return Some(VK_0 as u32 + (d - b'0') as u32);
                }
            }
            let _ = VK_9;
            let _ = VK_F12;
            let _ = VK_NUMPAD9;
            return None;
        }
    };
    Some(vk)
}
