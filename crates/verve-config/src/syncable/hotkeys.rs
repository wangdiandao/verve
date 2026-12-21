use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ConfigError;

/// Global desktop shortcut bindings persisted in `settings.toml`.
///
/// All action bindings default to `None` and `enabled` defaults to `false` so a fresh
/// installation registers zero global hotkeys and never conflicts with OS or user shortcuts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeysConfig {
    /// Whether global OS hotkeys are active.
    pub enabled: bool,
    /// Shortcut to show or hide the main Verve window (for example `"Ctrl+Alt+V"`).
    pub toggle_window: Option<String>,
    /// Shortcut to toggle OS system proxy on or off.
    pub toggle_system_proxy: Option<String>,
    /// Shortcut to toggle TUN virtual interface capture on or off.
    pub toggle_tun: Option<String>,
    /// Shortcut to cycle proxy routing mode (`rule -> global -> direct -> rule`).
    pub cycle_proxy_mode: Option<String>,
    /// Shortcut to restart the managed Mihomo kernel.
    pub restart_kernel: Option<String>,
}

impl HotkeysConfig {
    /// Returns all currently assigned `(action_key, canonical_shortcut)` pairs in stable order.
    pub fn bindings(&self) -> Vec<(&'static str, &str)> {
        let mut out = Vec::new();
        for (name, binding) in [
            ("toggle_window", self.toggle_window.as_deref()),
            ("toggle_system_proxy", self.toggle_system_proxy.as_deref()),
            ("toggle_tun", self.toggle_tun.as_deref()),
            ("cycle_proxy_mode", self.cycle_proxy_mode.as_deref()),
            ("restart_kernel", self.restart_kernel.as_deref()),
        ] {
            if let Some(shortcut) = binding {
                out.push((name, shortcut));
            }
        }
        out
    }

    /// Normalizes all configured shortcuts to canonical form (`Win+Ctrl+Alt+Shift+<Key>`),
    /// clears blank bindings to `None`, validates syntax, and rejects duplicate bindings
    /// across distinct actions.
    pub fn normalize_and_validate(&mut self) -> Result<(), ConfigError> {
        let mut seen: BTreeMap<String, &'static str> = BTreeMap::new();
        for (field, slot) in [
            ("hotkeys.toggle_window", &mut self.toggle_window),
            ("hotkeys.toggle_system_proxy", &mut self.toggle_system_proxy),
            ("hotkeys.toggle_tun", &mut self.toggle_tun),
            ("hotkeys.cycle_proxy_mode", &mut self.cycle_proxy_mode),
            ("hotkeys.restart_kernel", &mut self.restart_kernel),
        ] {
            if let Some(raw) = slot.take() {
                if raw.trim().is_empty() {
                    continue;
                }
                let canonical = normalize_hotkey_shortcut_for_field(field, &raw)?;
                if let Some(existing) = seen.insert(canonical.clone(), field) {
                    return Err(ConfigError::InvalidField {
                        field,
                        value: canonical,
                        reason: format!(
                            "duplicate hotkey binding already assigned to `{existing}`"
                        ),
                    });
                }
                *slot = Some(canonical);
            }
        }
        Ok(())
    }
}

/// Validates and normalizes a global hotkey shortcut string into canonical form
/// (`Win+Ctrl+Alt+Shift+<Key>`, for example `"Ctrl+Alt+V"` or `"Win+Alt+T"`).
///
/// Rules (aligned 1:1 with `verve-sys::HotkeySpec`):
/// - Requires at least one modifier (`Win`, `Ctrl`, `Alt`, or `Shift`).
/// - Rejects duplicate modifiers, empty segments, and missing or multiple primary keys.
/// - Accepts `A`–`Z`, `0`–`9`, `F1`–`F24`, navigation keys (`Space`, `Tab`, `Enter`,
///   `Backspace`, `Insert`, `Delete`, `Home`, `End`, `PageUp`, `PageDown`, `Up`, `Down`,
///   `Left`, `Right`), and OEM punctuation keys (`Minus`, `Equal`, `Plus`, `BracketLeft`,
///   `BracketRight`, `Backslash`, `Semicolon`, `Quote`, `Comma`, `Period`, `Slash`,
///   `Backquote`). `Escape` is intentionally disallowed because Windows reserves
///   `Ctrl+Esc` / `Alt+Esc`.
pub fn normalize_hotkey_shortcut(raw: &str) -> Result<String, ConfigError> {
    normalize_hotkey_shortcut_for_field("hotkeys", raw)
}

fn normalize_hotkey_shortcut_for_field(
    field: &'static str,
    raw: &str,
) -> Result<String, ConfigError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ConfigError::InvalidField {
            field,
            value: raw.to_owned(),
            reason: "hotkey shortcut must not be empty".into(),
        });
    }

    // Support literal trailing `+` key syntax (e.g. `"Ctrl++"` or `"Ctrl+Alt++"`) matching
    // `verve-sys::HotkeySpec::parse`, while still rejecting `"Ctrl++V"`, `"+V"`, or `"Ctrl+++"`.
    let (split_part, trailing_plus) = if let Some(prefix) = trimmed.strip_suffix("++") {
        let prefix_trimmed = prefix.trim();
        if prefix_trimmed.is_empty() || prefix_trimmed.ends_with('+') {
            return Err(ConfigError::InvalidField {
                field,
                value: raw.to_owned(),
                reason: "hotkey shortcut contains an empty '+' segment".into(),
            });
        }
        (prefix_trimmed, true)
    } else {
        (trimmed, false)
    };

    let mut has_ctrl = false;
    let mut has_alt = false;
    let mut has_shift = false;
    let mut has_win = false;
    let mut primary_key: Option<String> = trailing_plus.then(|| "Plus".to_owned());

    for segment in split_part.split('+') {
        let token = segment.trim();
        if token.is_empty() {
            return Err(ConfigError::InvalidField {
                field,
                value: raw.to_owned(),
                reason: "hotkey shortcut contains an empty '+' segment".into(),
            });
        }

        let lower = token.to_ascii_lowercase();
        match lower.as_str() {
            "ctrl" | "control" => {
                if has_ctrl {
                    return Err(ConfigError::InvalidField {
                        field,
                        value: raw.to_owned(),
                        reason: "duplicate modifier `Ctrl`".into(),
                    });
                }
                has_ctrl = true;
            }
            "alt" | "opt" | "option" => {
                if has_alt {
                    return Err(ConfigError::InvalidField {
                        field,
                        value: raw.to_owned(),
                        reason: "duplicate modifier `Alt`".into(),
                    });
                }
                has_alt = true;
            }
            "shift" => {
                if has_shift {
                    return Err(ConfigError::InvalidField {
                        field,
                        value: raw.to_owned(),
                        reason: "duplicate modifier `Shift`".into(),
                    });
                }
                has_shift = true;
            }
            "win" | "super" | "meta" | "cmd" | "command" => {
                if has_win {
                    return Err(ConfigError::InvalidField {
                        field,
                        value: raw.to_owned(),
                        reason: "duplicate modifier `Win`".into(),
                    });
                }
                has_win = true;
            }
            _ => {
                if primary_key.is_some() {
                    return Err(ConfigError::InvalidField {
                        field,
                        value: raw.to_owned(),
                        reason: "hotkey shortcut must contain exactly one primary key".into(),
                    });
                }
                let canonical_key =
                    normalize_primary_key(token).ok_or_else(|| ConfigError::InvalidField {
                        field,
                        value: raw.to_owned(),
                        reason: format!("unsupported hotkey key `{token}`"),
                    })?;
                primary_key = Some(canonical_key);
            }
        }
    }

    if !(has_ctrl || has_alt || has_shift || has_win) {
        return Err(ConfigError::InvalidField {
            field,
            value: raw.to_owned(),
            reason: "hotkey shortcut must include at least one modifier (Ctrl, Alt, Shift, or Win)"
                .into(),
        });
    }

    let key = primary_key.ok_or_else(|| ConfigError::InvalidField {
        field,
        value: raw.to_owned(),
        reason: "hotkey shortcut must include a primary key after modifiers".into(),
    })?;

    let mut parts = Vec::with_capacity(5);
    if has_win {
        parts.push("Win".to_owned());
    }
    if has_ctrl {
        parts.push("Ctrl".to_owned());
    }
    if has_alt {
        parts.push("Alt".to_owned());
    }
    if has_shift {
        parts.push("Shift".to_owned());
    }
    parts.push(key);
    Ok(parts.join("+"))
}

fn normalize_primary_key(token: &str) -> Option<String> {
    if token.len() == 1 {
        let ch = token.chars().next()?;
        if ch.is_ascii_alphabetic() {
            return Some(ch.to_ascii_uppercase().to_string());
        }
        if ch.is_ascii_digit() {
            return Some(ch.to_string());
        }
    }

    let lower = token.to_ascii_lowercase();
    if let Some(num_str) = lower.strip_prefix('f') {
        if !num_str.is_empty()
            && !num_str.starts_with('0')
            && num_str.bytes().all(|b| b.is_ascii_digit())
            && let Ok(num) = num_str.parse::<u8>()
            && (1..=24).contains(&num)
        {
            return Some(format!("F{num}"));
        }
        return None;
    }

    let named = match lower.as_str() {
        "space" | "spacebar" => "Space",
        "tab" => "Tab",
        "enter" | "return" => "Enter",
        "backspace" | "bs" => "Backspace",
        "insert" | "ins" => "Insert",
        "delete" | "del" => "Delete",
        "home" => "Home",
        "end" => "End",
        "pageup" | "pgup" => "PageUp",
        "pagedown" | "pgdn" | "pgdown" => "PageDown",
        "up" | "arrowup" => "Up",
        "down" | "arrowdown" => "Down",
        "left" | "arrowleft" => "Left",
        "right" | "arrowright" => "Right",
        "-" | "minus" | "hyphen" => "Minus",
        "=" | "equal" | "equals" => "Equal",
        "+" | "plus" => "Plus",
        "[" | "bracketleft" | "lbracket" => "BracketLeft",
        "]" | "bracketright" | "rbracket" => "BracketRight",
        "\\" | "backslash" => "Backslash",
        ";" | "semicolon" => "Semicolon",
        "'" | "quote" | "apostrophe" => "Quote",
        "," | "comma" => "Comma",
        "." | "period" | "dot" => "Period",
        "/" | "slash" => "Slash",
        "`" | "backquote" | "grave" | "tilde" => "Backquote",
        _ => return None,
    };
    Some(named.to_owned())
}
