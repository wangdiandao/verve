use gpui::Keystroke;

/// Formats a captured GPUI [`Keystroke`] into Verve's canonical global hotkey syntax
/// (`Win+Ctrl+Alt+Shift+<Key>`), matching [`verve_core::sys::HotkeySpec`].
///
/// Returns `None` for standalone modifier presses, bare keys without any modifier, `Escape`,
/// or keys not supported by [`verve_core::sys::HotkeySpec`].
#[must_use]
pub fn format_recorded_hotkey(keystroke: &Keystroke) -> Option<String> {
    let raw_key = if keystroke.key == " " {
        " "
    } else {
        keystroke.key.trim()
    };
    if raw_key.is_empty() {
        return None;
    }

    let lower = raw_key.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "escape"
            | "esc"
            | "control"
            | "ctrl"
            | "shift"
            | "alt"
            | "option"
            | "opt"
            | "platform"
            | "meta"
            | "super"
            | "win"
            | "cmd"
            | "command"
            | "capslock"
            | "fn"
    ) {
        return None;
    }

    let mods = &keystroke.modifiers;
    if !(mods.platform || mods.control || mods.alt || mods.shift) {
        return None;
    }

    let primary_key = format_primary_hotkey_token(raw_key, &lower)?;

    let mut parts: Vec<&str> = Vec::with_capacity(5);
    if mods.platform {
        parts.push("Win");
    }
    if mods.control {
        parts.push("Ctrl");
    }
    if mods.alt {
        parts.push("Alt");
    }
    if mods.shift {
        parts.push("Shift");
    }

    let mut formatted = parts.join("+");
    formatted.push('+');
    formatted.push_str(&primary_key);
    Some(formatted)
}

fn format_primary_hotkey_token(raw_key: &str, lower: &str) -> Option<String> {
    if raw_key.len() == 1 {
        let byte = raw_key.as_bytes()[0];
        if byte.is_ascii_alphabetic() {
            return Some(((byte as char).to_ascii_uppercase()).to_string());
        }
        if byte.is_ascii_digit() {
            return Some((byte as char).to_string());
        }
        return match byte {
            b' ' => Some("Space".to_owned()),
            b'-' => Some("Minus".to_owned()),
            b'=' => Some("Equal".to_owned()),
            b'+' => Some("Plus".to_owned()),
            b'[' => Some("BracketLeft".to_owned()),
            b']' => Some("BracketRight".to_owned()),
            b'\\' => Some("Backslash".to_owned()),
            b';' => Some("Semicolon".to_owned()),
            b'\'' => Some("Quote".to_owned()),
            b',' => Some("Comma".to_owned()),
            b'.' => Some("Period".to_owned()),
            b'/' => Some("Slash".to_owned()),
            b'`' => Some("Backquote".to_owned()),
            _ => None,
        };
    }

    if let Some(rest) = lower.strip_prefix('f')
        && !rest.is_empty()
        && !rest.starts_with('0')
        && rest.bytes().all(|b| b.is_ascii_digit())
    {
        return rest
            .parse::<u8>()
            .ok()
            .filter(|n| (1..=24).contains(n))
            .map(|n| format!("F{n}"));
    }

    match lower {
        "space" | "spacebar" => Some("Space".to_owned()),
        "tab" => Some("Tab".to_owned()),
        "enter" | "return" => Some("Enter".to_owned()),
        "backspace" | "bs" => Some("Backspace".to_owned()),
        "delete" | "del" => Some("Delete".to_owned()),
        "insert" | "ins" => Some("Insert".to_owned()),
        "home" => Some("Home".to_owned()),
        "end" => Some("End".to_owned()),
        "pageup" | "pgup" => Some("PageUp".to_owned()),
        "pagedown" | "pgdn" | "pgdown" => Some("PageDown".to_owned()),
        "up" | "arrowup" => Some("Up".to_owned()),
        "down" | "arrowdown" => Some("Down".to_owned()),
        "left" | "arrowleft" => Some("Left".to_owned()),
        "right" | "arrowright" => Some("Right".to_owned()),
        "minus" | "hyphen" => Some("Minus".to_owned()),
        "equal" | "equals" => Some("Equal".to_owned()),
        "plus" => Some("Plus".to_owned()),
        "bracketleft" | "lbracket" => Some("BracketLeft".to_owned()),
        "bracketright" | "rbracket" => Some("BracketRight".to_owned()),
        "backslash" => Some("Backslash".to_owned()),
        "semicolon" => Some("Semicolon".to_owned()),
        "quote" | "apostrophe" => Some("Quote".to_owned()),
        "comma" => Some("Comma".to_owned()),
        "period" | "dot" => Some("Period".to_owned()),
        "slash" => Some("Slash".to_owned()),
        "backquote" | "grave" | "tilde" => Some("Backquote".to_owned()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Modifiers;
    use verve_core::config::HotkeysConfig;
    use verve_core::sys::HotkeySpec;

    fn ks(key: &str, control: bool, alt: bool, shift: bool, platform: bool) -> Keystroke {
        Keystroke {
            modifiers: Modifiers {
                control,
                alt,
                shift,
                platform,
                function: false,
            },
            key: key.to_owned(),
            key_char: None,
        }
    }

    #[test]
    fn formats_recorded_hotkeys_in_canonical_spec_order() {
        let cases = [
            (ks("v", true, false, true, false), Some("Ctrl+Shift+V")),
            (ks("p", true, true, false, false), Some("Ctrl+Alt+P")),
            (ks("f5", false, true, true, true), Some("Win+Alt+Shift+F5")),
            (ks("1", true, false, false, false), Some("Ctrl+1")),
            (
                ks("space", true, true, false, false),
                Some("Ctrl+Alt+Space"),
            ),
            (
                ks("arrowup", true, false, true, false),
                Some("Ctrl+Shift+Up"),
            ),
            (ks("-", true, true, false, false), Some("Ctrl+Alt+Minus")),
            (ks("+", true, false, false, false), Some("Ctrl+Plus")),
            (ks("plus", true, true, false, false), Some("Ctrl+Alt+Plus")),
            (ks("f13", true, false, false, false), Some("Ctrl+F13")),
            (ks("f24", true, false, true, false), Some("Ctrl+Shift+F24")),
        ];
        for (input, expected) in cases {
            let formatted = format_recorded_hotkey(&input);
            assert_eq!(formatted.as_deref(), expected);
            if let Some(ref s) = formatted {
                assert!(
                    HotkeySpec::parse(s).is_ok(),
                    "formatted hotkey `{s}` must be accepted by HotkeySpec::parse"
                );
            }
        }
    }

    #[test]
    fn every_recorder_token_passes_both_hotkey_spec_and_hotkeys_config_validation() {
        let mut raw_keys: Vec<String> = Vec::new();
        raw_keys.extend(('a'..='z').map(|c| c.to_string()));
        raw_keys.extend(('0'..='9').map(|c| c.to_string()));
        raw_keys.extend((1u8..=24).map(|n| format!("f{n}")));
        raw_keys.extend(
            [
                " ",
                "space",
                "spacebar",
                "tab",
                "enter",
                "return",
                "backspace",
                "bs",
                "delete",
                "del",
                "insert",
                "ins",
                "home",
                "end",
                "pageup",
                "pgup",
                "pagedown",
                "pgdn",
                "pgdown",
                "up",
                "arrowup",
                "down",
                "arrowdown",
                "left",
                "arrowleft",
                "right",
                "arrowright",
                "-",
                "minus",
                "hyphen",
                "=",
                "equal",
                "equals",
                "+",
                "plus",
                "[",
                "bracketleft",
                "lbracket",
                "]",
                "bracketright",
                "rbracket",
                "\\",
                "backslash",
                ";",
                "semicolon",
                "'",
                "quote",
                "apostrophe",
                ",",
                "comma",
                ".",
                "period",
                "dot",
                "/",
                "slash",
                "`",
                "backquote",
                "grave",
                "tilde",
            ]
            .into_iter()
            .map(str::to_owned),
        );

        for raw in raw_keys {
            let formatted = format_recorded_hotkey(&ks(&raw, true, true, false, false))
                .unwrap_or_else(|| panic!("recorder should accept key token `{raw}`"));
            let spec = HotkeySpec::parse(&formatted).unwrap_or_else(|err| {
                panic!(
                    "HotkeySpec::parse rejected recorder output `{formatted}` (from `{raw}`): {err}"
                )
            });
            assert_eq!(spec.to_canonical_string(), formatted);

            let mut cfg = HotkeysConfig {
                enabled: true,
                toggle_window: Some(formatted.clone()),
                ..HotkeysConfig::default()
            };
            cfg.normalize_and_validate().unwrap_or_else(|err| {
                panic!(
                    "HotkeysConfig::normalize_and_validate rejected recorder output `{formatted}` (from `{raw}`): {err}"
                )
            });
            assert_eq!(cfg.toggle_window.as_deref(), Some(formatted.as_str()));
        }
    }

    #[test]
    fn ignores_escape_standalone_modifiers_and_unmodified_keys() {
        assert_eq!(
            format_recorded_hotkey(&ks("escape", false, false, false, false)),
            None
        );
        assert_eq!(
            format_recorded_hotkey(&ks("escape", true, false, false, false)),
            None
        );
        assert_eq!(
            format_recorded_hotkey(&ks("control", true, false, false, false)),
            None
        );
        assert_eq!(
            format_recorded_hotkey(&ks("shift", true, false, true, false)),
            None
        );
        assert_eq!(
            format_recorded_hotkey(&ks("alt", false, true, false, false)),
            None
        );
        assert_eq!(
            format_recorded_hotkey(&ks("platform", false, false, false, true)),
            None
        );
        assert_eq!(
            format_recorded_hotkey(&ks("v", false, false, false, false)),
            None
        );
        assert_eq!(
            format_recorded_hotkey(&ks("f1", false, false, false, false)),
            None
        );
        assert_eq!(
            format_recorded_hotkey(&ks("", true, false, false, false)),
            None
        );
    }
}
