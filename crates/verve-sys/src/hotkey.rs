//! Global hotkey specification parsing, validation, and OS registration manager.
//!
//! On Windows, [`GlobalHotkeyManager`] runs a dedicated lightweight Win32 message-only
//! thread backed by `RegisterHotKey` / `UnregisterHotKey` and `PostThreadMessageW`,
//! emitting [`crate::OsEvent::HotkeyTriggered`] onto an [`crate::OsEventBus`] whenever a registered
//! shortcut fires. On non-Windows targets, it compiles as a clean no-op stub that reports
//! [`HotkeyRegistrationFailureKind::UnsupportedPlatform`] when bindings are requested.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

/// Core Verve actions that can be bound to global OS hotkeys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HotkeyAction {
    /// Show or hide the main Verve window.
    ToggleWindow,
    /// Toggle OS system proxy takeover.
    ToggleSystemProxy,
    /// Toggle TUN virtual interface mode.
    ToggleTun,
    /// Cycle through proxy routing modes (Rule, Global, Direct).
    CycleProxyMode,
    /// Restart the active proxy kernel.
    RestartKernel,
}

impl HotkeyAction {
    /// All supported hotkey actions in canonical display order.
    pub const ALL: [Self; 5] = [
        Self::ToggleWindow,
        Self::ToggleSystemProxy,
        Self::ToggleTun,
        Self::CycleProxyMode,
        Self::RestartKernel,
    ];

    /// Returns the canonical `snake_case` identifier for this action.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ToggleWindow => "toggle_window",
            Self::ToggleSystemProxy => "toggle_system_proxy",
            Self::ToggleTun => "toggle_tun",
            Self::CycleProxyMode => "cycle_proxy_mode",
            Self::RestartKernel => "restart_kernel",
        }
    }

    #[cfg(windows)]
    pub(crate) const fn win32_id(self) -> i32 {
        match self {
            Self::ToggleWindow => 1,
            Self::ToggleSystemProxy => 2,
            Self::ToggleTun => 3,
            Self::CycleProxyMode => 4,
            Self::RestartKernel => 5,
        }
    }

    #[cfg(windows)]
    pub(crate) const fn from_win32_id(id: i32) -> Option<Self> {
        match id {
            1 => Some(Self::ToggleWindow),
            2 => Some(Self::ToggleSystemProxy),
            3 => Some(Self::ToggleTun),
            4 => Some(Self::CycleProxyMode),
            5 => Some(Self::RestartKernel),
            _ => None,
        }
    }
}

impl fmt::Display for HotkeyAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for HotkeyAction {
    type Err = HotkeyParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let normalized = s.trim().to_ascii_lowercase().replace('-', "_");
        match normalized.as_str() {
            "toggle_window" | "togglewindow" => Ok(Self::ToggleWindow),
            "toggle_system_proxy" | "togglesystemproxy" => Ok(Self::ToggleSystemProxy),
            "toggle_tun" | "toggletun" => Ok(Self::ToggleTun),
            "cycle_proxy_mode" | "cycleproxymode" => Ok(Self::CycleProxyMode),
            "restart_kernel" | "restartkernel" => Ok(Self::RestartKernel),
            _ => Err(HotkeyParseError::UnsupportedToken(s.trim().to_owned())),
        }
    }
}

/// Modifier key flags required for a global hotkey.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
pub struct HotkeyModifiers {
    /// Control key (`Ctrl`).
    pub ctrl: bool,
    /// Alt / Option key (`Alt`).
    pub alt: bool,
    /// Shift key (`Shift`).
    pub shift: bool,
    /// Windows / Super / Command key (`Win`).
    pub meta: bool,
}

impl HotkeyModifiers {
    /// Returns `true` when no modifier keys are enabled.
    pub const fn is_empty(self) -> bool {
        !(self.ctrl || self.alt || self.shift || self.meta)
    }

    /// Returns the number of active modifier keys.
    pub const fn count(self) -> u8 {
        (self.ctrl as u8) + (self.alt as u8) + (self.shift as u8) + (self.meta as u8)
    }

    #[cfg(windows)]
    pub(crate) const fn to_win32_flags(self) -> u32 {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
        };

        let mut flags = MOD_NOREPEAT;
        if self.ctrl {
            flags |= MOD_CONTROL;
        }
        if self.alt {
            flags |= MOD_ALT;
        }
        if self.shift {
            flags |= MOD_SHIFT;
        }
        if self.meta {
            flags |= MOD_WIN;
        }
        flags
    }
}

/// Supported primary (non-modifier) keys for global hotkeys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum HotkeyKey {
    /// Uppercase ASCII letter `A`..=`Z`.
    Letter(char),
    /// Decimal digit `0`..=`9`.
    Digit(u8),
    /// Function key `F1`..=`F24` (stored as `1..=24`).
    Function(u8),
    /// Numpad digit `Numpad0`..=`Numpad9` (stored as `0..=9`).
    Numpad(u8),
    /// Numpad multiply key (`NumpadMultiply`).
    NumpadMultiply,
    /// Numpad add key (`NumpadAdd`).
    NumpadAdd,
    /// Numpad subtract key (`NumpadSubtract`).
    NumpadSubtract,
    /// Numpad decimal key (`NumpadDecimal`).
    NumpadDecimal,
    /// Numpad divide key (`NumpadDivide`).
    NumpadDivide,
    /// Escape key (`Escape`).
    Escape,
    /// Print Screen key (`PrintScreen`).
    PrintScreen,
    /// Pause / Break key (`Pause`).
    Pause,
    /// Scroll Lock key (`ScrollLock`).
    ScrollLock,
    /// Media Play/Pause key (`MediaPlayPause`).
    MediaPlayPause,
    /// Media Stop key (`MediaStop`).
    MediaStop,
    /// Media Next Track key (`MediaNextTrack`).
    MediaNextTrack,
    /// Media Previous Track key (`MediaPrevTrack`).
    MediaPrevTrack,
    /// Volume Mute key (`VolumeMute`).
    VolumeMute,
    /// Volume Down key (`VolumeDown`).
    VolumeDown,
    /// Volume Up key (`VolumeUp`).
    VolumeUp,
    /// Spacebar (`Space`).
    Space,
    /// Tab key (`Tab`).
    Tab,
    /// Enter / Return key (`Enter`).
    Enter,
    /// Backspace key (`Backspace`).
    Backspace,
    /// Delete key (`Delete`).
    Delete,
    /// Insert key (`Insert`).
    Insert,
    /// Home key (`Home`).
    Home,
    /// End key (`End`).
    End,
    /// Page Up key (`PageUp`).
    PageUp,
    /// Page Down key (`PageDown`).
    PageDown,
    /// Up arrow key (`Up`).
    Up,
    /// Down arrow key (`Down`).
    Down,
    /// Left arrow key (`Left`).
    Left,
    /// Right arrow key (`Right`).
    Right,
    /// Minus / Hyphen key (`Minus`).
    Minus,
    /// Equals key (`Equal`).
    Equal,
    /// Plus key (`Plus`, `+`).
    Plus,
    /// Left bracket key (`BracketLeft`).
    BracketLeft,
    /// Right bracket key (`BracketRight`).
    BracketRight,
    /// Backslash key (`Backslash`).
    Backslash,
    /// Semicolon key (`Semicolon`).
    Semicolon,
    /// Single quote / apostrophe key (`Quote`).
    Quote,
    /// Comma key (`Comma`).
    Comma,
    /// Period key (`Period`).
    Period,
    /// Forward slash key (`Slash`).
    Slash,
    /// Backquote / grave accent key (`Backquote`).
    Backquote,
}

impl HotkeyKey {
    /// Validates invariants for keys constructed programmatically and normalizes ASCII letters.
    fn normalize(self) -> Result<Self, HotkeyParseError> {
        match self {
            Self::Letter(ch) if ch.is_ascii_alphabetic() => {
                Ok(Self::Letter(ch.to_ascii_uppercase()))
            }
            Self::Letter(ch) => Err(HotkeyParseError::UnsupportedToken(ch.to_string())),
            Self::Digit(d) if d <= 9 => Ok(Self::Digit(d)),
            Self::Digit(d) => Err(HotkeyParseError::UnsupportedToken(d.to_string())),
            Self::Function(n) if (1..=24).contains(&n) => Ok(Self::Function(n)),
            Self::Function(n) => Err(HotkeyParseError::UnsupportedToken(format!("F{n}"))),
            Self::Numpad(d) if d <= 9 => Ok(Self::Numpad(d)),
            Self::Numpad(d) => Err(HotkeyParseError::UnsupportedToken(format!("Numpad{d}"))),
            other => Ok(other),
        }
    }

    fn parse_token(token: &str) -> Option<Self> {
        if token.len() == 1 {
            let byte = token.as_bytes()[0];
            if byte.is_ascii_alphabetic() {
                return Some(Self::Letter((byte as char).to_ascii_uppercase()));
            }
            if byte.is_ascii_digit() {
                return Some(Self::Digit(byte - b'0'));
            }
            return match byte {
                b'-' => Some(Self::Minus),
                b'=' => Some(Self::Equal),
                b'+' => Some(Self::Plus),
                b'[' => Some(Self::BracketLeft),
                b']' => Some(Self::BracketRight),
                b'\\' => Some(Self::Backslash),
                b';' => Some(Self::Semicolon),
                b'\'' => Some(Self::Quote),
                b',' => Some(Self::Comma),
                b'.' => Some(Self::Period),
                b'/' => Some(Self::Slash),
                b'`' => Some(Self::Backquote),
                _ => None,
            };
        }

        let lower = token.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix('f')
            && !rest.is_empty()
            && !rest.starts_with('0')
            && rest.bytes().all(|b| b.is_ascii_digit())
        {
            return rest
                .parse::<u8>()
                .ok()
                .filter(|n| (1..=24).contains(n))
                .map(Self::Function);
        }

        if let Some(rest) = lower
            .strip_prefix("numpad")
            .or_else(|| lower.strip_prefix("num"))
            && rest.len() == 1
            && rest.as_bytes()[0].is_ascii_digit()
        {
            return Some(Self::Numpad(rest.as_bytes()[0] - b'0'));
        }

        match lower.as_str() {
            "numpadmultiply" | "nummultiply" | "num*" => Some(Self::NumpadMultiply),
            "numpadadd" | "numadd" | "num+" => Some(Self::NumpadAdd),
            "numpadsubtract" | "numsubtract" | "num-" => Some(Self::NumpadSubtract),
            "numpaddecimal" | "numdecimal" | "num." => Some(Self::NumpadDecimal),
            "numpaddivide" | "numdivide" | "num/" => Some(Self::NumpadDivide),
            "escape" | "esc" => Some(Self::Escape),
            "printscreen" | "prtsc" | "prtscn" | "snapshot" => Some(Self::PrintScreen),
            "pause" | "break" => Some(Self::Pause),
            "scrolllock" | "scroll" => Some(Self::ScrollLock),
            "mediaplaypause" | "playpause" => Some(Self::MediaPlayPause),
            "mediastop" => Some(Self::MediaStop),
            "medianexttrack" | "medianext" => Some(Self::MediaNextTrack),
            "mediaprevtrack" | "mediaprevioustrack" | "mediaprev" => Some(Self::MediaPrevTrack),
            "volumemute" | "audiovolumemute" => Some(Self::VolumeMute),
            "volumedown" | "audiovolumedown" => Some(Self::VolumeDown),
            "volumeup" | "audiovolumeup" => Some(Self::VolumeUp),
            "space" | "spacebar" => Some(Self::Space),
            "tab" => Some(Self::Tab),
            "enter" | "return" => Some(Self::Enter),
            "backspace" | "bs" => Some(Self::Backspace),
            "delete" | "del" => Some(Self::Delete),
            "insert" | "ins" => Some(Self::Insert),
            "home" => Some(Self::Home),
            "end" => Some(Self::End),
            "pageup" | "pgup" => Some(Self::PageUp),
            "pagedown" | "pgdn" | "pgdown" => Some(Self::PageDown),
            "up" | "arrowup" => Some(Self::Up),
            "down" | "arrowdown" => Some(Self::Down),
            "left" | "arrowleft" => Some(Self::Left),
            "right" | "arrowright" => Some(Self::Right),
            "minus" | "hyphen" => Some(Self::Minus),
            "equal" | "equals" => Some(Self::Equal),
            "plus" => Some(Self::Plus),
            "bracketleft" | "lbracket" => Some(Self::BracketLeft),
            "bracketright" | "rbracket" => Some(Self::BracketRight),
            "backslash" => Some(Self::Backslash),
            "semicolon" => Some(Self::Semicolon),
            "quote" | "apostrophe" => Some(Self::Quote),
            "comma" => Some(Self::Comma),
            "period" | "dot" => Some(Self::Period),
            "slash" => Some(Self::Slash),
            "backquote" | "grave" | "tilde" => Some(Self::Backquote),
            _ => None,
        }
    }

    #[cfg(windows)]
    fn oem_char_for_layout(self) -> Option<(char, u16)> {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            VK_OEM_1, VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5, VK_OEM_6, VK_OEM_7, VK_OEM_COMMA,
            VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS,
        };
        match self {
            Self::Minus => Some(('-', VK_OEM_MINUS)),
            Self::Equal => Some(('=', VK_OEM_PLUS)),
            Self::Plus => Some(('+', VK_OEM_PLUS)),
            Self::BracketLeft => Some(('[', VK_OEM_4)),
            Self::BracketRight => Some((']', VK_OEM_6)),
            Self::Backslash => Some(('\\', VK_OEM_5)),
            Self::Semicolon => Some((';', VK_OEM_1)),
            Self::Quote => Some(('\'', VK_OEM_7)),
            Self::Comma => Some((',', VK_OEM_COMMA)),
            Self::Period => Some(('.', VK_OEM_PERIOD)),
            Self::Slash => Some(('/', VK_OEM_2)),
            Self::Backquote => Some(('`', VK_OEM_3)),
            _ => None,
        }
    }

    #[cfg(windows)]
    pub(crate) fn to_win32_vk(self) -> u32 {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            GetKeyboardLayout, VK_ADD, VK_BACK, VK_DECIMAL, VK_DELETE, VK_DIVIDE, VK_DOWN, VK_END,
            VK_ESCAPE, VK_F1, VK_HOME, VK_INSERT, VK_LEFT, VK_MEDIA_NEXT_TRACK,
            VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_MEDIA_STOP, VK_MULTIPLY, VK_NEXT,
            VK_NUMPAD0, VK_PAUSE, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SCROLL, VK_SNAPSHOT, VK_SPACE,
            VK_SUBTRACT, VK_TAB, VK_UP, VK_VOLUME_DOWN, VK_VOLUME_MUTE, VK_VOLUME_UP, VkKeyScanExW,
        };

        // Resolve OEM punctuation keys against the active thread's keyboard layout so non-US
        // keyboards (DE/FR/UK/JP/etc.) map punctuation symbols to the right virtual-key code.
        if let Some((ch, fallback_vk)) = self.oem_char_for_layout() {
            // SAFETY: `GetKeyboardLayout(0)` queries the current thread's active HKL, and
            // `VkKeyScanExW` translates a UTF-16 code unit into `(shift_state << 8) | vk`.
            let scan = unsafe { VkKeyScanExW(ch as u16, GetKeyboardLayout(0)) };
            if scan != -1 {
                let vk = (scan as u16) & 0x00FF;
                if vk != 0 {
                    return u32::from(vk);
                }
            }
            return u32::from(fallback_vk);
        }

        match self {
            Self::Letter(ch) => u32::from(ch as u8),
            Self::Digit(d) => u32::from(b'0' + d),
            Self::Function(n) => u32::from(VK_F1) + u32::from(n - 1),
            Self::Numpad(d) => u32::from(VK_NUMPAD0) + u32::from(d),
            Self::NumpadMultiply => u32::from(VK_MULTIPLY),
            Self::NumpadAdd => u32::from(VK_ADD),
            Self::NumpadSubtract => u32::from(VK_SUBTRACT),
            Self::NumpadDecimal => u32::from(VK_DECIMAL),
            Self::NumpadDivide => u32::from(VK_DIVIDE),
            Self::Escape => u32::from(VK_ESCAPE),
            Self::PrintScreen => u32::from(VK_SNAPSHOT),
            Self::Pause => u32::from(VK_PAUSE),
            Self::ScrollLock => u32::from(VK_SCROLL),
            Self::MediaPlayPause => u32::from(VK_MEDIA_PLAY_PAUSE),
            Self::MediaStop => u32::from(VK_MEDIA_STOP),
            Self::MediaNextTrack => u32::from(VK_MEDIA_NEXT_TRACK),
            Self::MediaPrevTrack => u32::from(VK_MEDIA_PREV_TRACK),
            Self::VolumeMute => u32::from(VK_VOLUME_MUTE),
            Self::VolumeDown => u32::from(VK_VOLUME_DOWN),
            Self::VolumeUp => u32::from(VK_VOLUME_UP),
            Self::Space => u32::from(VK_SPACE),
            Self::Tab => u32::from(VK_TAB),
            Self::Enter => u32::from(VK_RETURN),
            Self::Backspace => u32::from(VK_BACK),
            Self::Delete => u32::from(VK_DELETE),
            Self::Insert => u32::from(VK_INSERT),
            Self::Home => u32::from(VK_HOME),
            Self::End => u32::from(VK_END),
            Self::PageUp => u32::from(VK_PRIOR),
            Self::PageDown => u32::from(VK_NEXT),
            Self::Up => u32::from(VK_UP),
            Self::Down => u32::from(VK_DOWN),
            Self::Left => u32::from(VK_LEFT),
            Self::Right => u32::from(VK_RIGHT),
            Self::Minus
            | Self::Equal
            | Self::Plus
            | Self::BracketLeft
            | Self::BracketRight
            | Self::Backslash
            | Self::Semicolon
            | Self::Quote
            | Self::Comma
            | Self::Period
            | Self::Slash
            | Self::Backquote => unreachable!("OEM punctuation keys handled above"),
        }
    }
}

impl fmt::Display for HotkeyKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Letter(ch) => write!(f, "{ch}"),
            Self::Digit(d) => write!(f, "{d}"),
            Self::Function(n) => write!(f, "F{n}"),
            Self::Numpad(d) => write!(f, "Numpad{d}"),
            Self::NumpadMultiply => f.write_str("NumpadMultiply"),
            Self::NumpadAdd => f.write_str("NumpadAdd"),
            Self::NumpadSubtract => f.write_str("NumpadSubtract"),
            Self::NumpadDecimal => f.write_str("NumpadDecimal"),
            Self::NumpadDivide => f.write_str("NumpadDivide"),
            Self::Escape => f.write_str("Escape"),
            Self::PrintScreen => f.write_str("PrintScreen"),
            Self::Pause => f.write_str("Pause"),
            Self::ScrollLock => f.write_str("ScrollLock"),
            Self::MediaPlayPause => f.write_str("MediaPlayPause"),
            Self::MediaStop => f.write_str("MediaStop"),
            Self::MediaNextTrack => f.write_str("MediaNextTrack"),
            Self::MediaPrevTrack => f.write_str("MediaPrevTrack"),
            Self::VolumeMute => f.write_str("VolumeMute"),
            Self::VolumeDown => f.write_str("VolumeDown"),
            Self::VolumeUp => f.write_str("VolumeUp"),
            Self::Space => f.write_str("Space"),
            Self::Tab => f.write_str("Tab"),
            Self::Enter => f.write_str("Enter"),
            Self::Backspace => f.write_str("Backspace"),
            Self::Delete => f.write_str("Delete"),
            Self::Insert => f.write_str("Insert"),
            Self::Home => f.write_str("Home"),
            Self::End => f.write_str("End"),
            Self::PageUp => f.write_str("PageUp"),
            Self::PageDown => f.write_str("PageDown"),
            Self::Up => f.write_str("Up"),
            Self::Down => f.write_str("Down"),
            Self::Left => f.write_str("Left"),
            Self::Right => f.write_str("Right"),
            Self::Minus => f.write_str("Minus"),
            Self::Equal => f.write_str("Equal"),
            Self::Plus => f.write_str("Plus"),
            Self::BracketLeft => f.write_str("BracketLeft"),
            Self::BracketRight => f.write_str("BracketRight"),
            Self::Backslash => f.write_str("Backslash"),
            Self::Semicolon => f.write_str("Semicolon"),
            Self::Quote => f.write_str("Quote"),
            Self::Comma => f.write_str("Comma"),
            Self::Period => f.write_str("Period"),
            Self::Slash => f.write_str("Slash"),
            Self::Backquote => f.write_str("Backquote"),
        }
    }
}

/// Advisory warning for shortcuts that collide with OS-reserved, IME, or in-app bindings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HotkeyConflictWarning {
    /// Reserved by the Windows shell/OS (for example `Win+L`, `Win+D`, `Win+E`, `Win+R`, `Win+V`).
    WindowsReserved(&'static str),
    /// Commonly bound by CJK/system Input Method Editors (for example `Ctrl+Space`, `Shift+Space`).
    ImeShortcut(&'static str),
    /// Collides with an in-app Verve shortcut (`Ctrl+1`..`Ctrl+5`, `Ctrl+B`, `Ctrl+K`, `Ctrl+F`).
    InAppShortcut(&'static str),
}

impl fmt::Display for HotkeyConflictWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WindowsReserved(reason) => write!(f, "Windows-reserved shortcut: {reason}"),
            Self::ImeShortcut(reason) => write!(f, "IME shortcut conflict: {reason}"),
            Self::InAppShortcut(reason) => write!(f, "in-app shortcut conflict: {reason}"),
        }
    }
}

/// Validation errors returned when parsing or constructing a [`HotkeySpec`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum HotkeyParseError {
    /// Shortcut string was empty or whitespace-only.
    #[error("hotkey shortcut must not be empty")]
    Empty,
    /// Shortcut contained an empty `+`-separated segment (such as `"Ctrl++V"`).
    #[error("hotkey shortcut contains an empty token")]
    EmptyToken,
    /// A modifier key was specified more than once.
    #[error("duplicate modifier `{0}` in hotkey shortcut")]
    DuplicateModifier(&'static str),
    /// More than one non-modifier key was specified.
    #[error("hotkey shortcut contains multiple primary keys")]
    MultipleKeys,
    /// No primary (non-modifier) key was specified.
    #[error("hotkey shortcut is missing a primary key")]
    MissingKey,
    /// No modifier key was specified.
    #[error("hotkey shortcut must include at least one modifier (Win, Ctrl, Alt, or Shift)")]
    MissingModifier,
    /// An unrecognized or unsupported key token was encountered.
    #[error("unsupported hotkey token `{0}`")]
    UnsupportedToken(String),
}

/// Validated, normalized global hotkey specification (for example `"Ctrl+Alt+V"`).
///
/// Guarantees at least one modifier key and a valid supported primary key.
/// Canonical display order is `Win`, `Ctrl`, `Alt`, `Shift`, followed by the primary key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct HotkeySpec {
    modifiers: HotkeyModifiers,
    key: HotkeyKey,
}

impl HotkeySpec {
    /// Constructs and validates a [`HotkeySpec`] from `modifiers` and `key`.
    pub fn new(modifiers: HotkeyModifiers, key: HotkeyKey) -> Result<Self, HotkeyParseError> {
        if modifiers.is_empty() {
            return Err(HotkeyParseError::MissingModifier);
        }
        let key = key.normalize()?;
        Ok(Self { modifiers, key })
    }

    /// Parses and validates a shortcut string such as `"Ctrl+Alt+V"`, `"Ctrl+Shift+P"`,
    /// `"Ctrl+Plus"`, `"Ctrl++"`, or `"Win+Alt+T"`.
    pub fn parse(input: &str) -> Result<Self, HotkeyParseError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(HotkeyParseError::Empty);
        }

        // Support literal trailing `+` key syntax (e.g. `"Ctrl++"` or `"Ctrl+Alt++"`) without
        // breaking `split('+')` error detection on `"Ctrl++V"`, `"+Ctrl+V"`, or `"Ctrl+V+"`.
        let (split_part, trailing_plus) = if let Some(prefix) = trimmed.strip_suffix("++") {
            let prefix_trimmed = prefix.trim();
            if prefix_trimmed.is_empty() || prefix_trimmed.ends_with('+') {
                return Err(HotkeyParseError::EmptyToken);
            }
            (prefix_trimmed, true)
        } else {
            (trimmed, false)
        };

        let mut modifiers = HotkeyModifiers::default();
        let mut primary_key: Option<HotkeyKey> = if trailing_plus {
            Some(HotkeyKey::Plus)
        } else {
            None
        };

        for raw_token in split_part.split('+') {
            let token = raw_token.trim();
            if token.is_empty() {
                return Err(HotkeyParseError::EmptyToken);
            }

            match token.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => {
                    if modifiers.ctrl {
                        return Err(HotkeyParseError::DuplicateModifier("Ctrl"));
                    }
                    modifiers.ctrl = true;
                }
                "alt" | "option" | "opt" => {
                    if modifiers.alt {
                        return Err(HotkeyParseError::DuplicateModifier("Alt"));
                    }
                    modifiers.alt = true;
                }
                "shift" => {
                    if modifiers.shift {
                        return Err(HotkeyParseError::DuplicateModifier("Shift"));
                    }
                    modifiers.shift = true;
                }
                "win" | "super" | "meta" | "cmd" | "command" => {
                    if modifiers.meta {
                        return Err(HotkeyParseError::DuplicateModifier("Win"));
                    }
                    modifiers.meta = true;
                }
                _ => {
                    let parsed = HotkeyKey::parse_token(token)
                        .ok_or_else(|| HotkeyParseError::UnsupportedToken(token.to_owned()))?;
                    if primary_key.is_some() {
                        return Err(HotkeyParseError::MultipleKeys);
                    }
                    primary_key = Some(parsed);
                }
            }
        }

        let key = primary_key.ok_or(HotkeyParseError::MissingKey)?;
        Self::new(modifiers, key)
    }

    /// Returns an advisory warning when this shortcut collides with a well-known Windows-reserved
    /// shortcut (`Win+L/D/E/R/V`, `Win+Tab`, `Ctrl+Alt+Delete`, etc.), common IME toggle
    /// (`Ctrl+Space`, `Shift+Space`, `Win+Space`), or Verve's own in-app shortcuts
    /// (`Ctrl+1`..`Ctrl+5`, `Ctrl+B`, `Ctrl+K`, `Ctrl+F`).
    pub const fn conflict_warning(&self) -> Option<HotkeyConflictWarning> {
        let m = self.modifiers;
        // Windows shell reserved shortcuts (Win + single key).
        if m.meta && !m.ctrl && !m.alt && !m.shift {
            match self.key {
                HotkeyKey::Letter('L') => {
                    return Some(HotkeyConflictWarning::WindowsReserved(
                        "Win+L locks Windows",
                    ));
                }
                HotkeyKey::Letter('D') => {
                    return Some(HotkeyConflictWarning::WindowsReserved(
                        "Win+D toggles the desktop",
                    ));
                }
                HotkeyKey::Letter('E') => {
                    return Some(HotkeyConflictWarning::WindowsReserved(
                        "Win+E opens File Explorer",
                    ));
                }
                HotkeyKey::Letter('R') => {
                    return Some(HotkeyConflictWarning::WindowsReserved(
                        "Win+R opens the Run dialog",
                    ));
                }
                HotkeyKey::Letter('V') => {
                    return Some(HotkeyConflictWarning::WindowsReserved(
                        "Win+V opens Clipboard History",
                    ));
                }
                HotkeyKey::Space => {
                    return Some(HotkeyConflictWarning::ImeShortcut(
                        "Win+Space switches Windows input language",
                    ));
                }
                HotkeyKey::Tab => {
                    return Some(HotkeyConflictWarning::WindowsReserved(
                        "Win+Tab opens Task View",
                    ));
                }
                _ => {}
            }
        }
        if m.ctrl && m.alt && !m.meta && !m.shift && matches!(self.key, HotkeyKey::Delete) {
            return Some(HotkeyConflictWarning::WindowsReserved(
                "Ctrl+Alt+Delete is reserved by Windows security",
            ));
        }
        // Common CJK IME toggles.
        if m.ctrl && !m.alt && !m.meta && !m.shift && matches!(self.key, HotkeyKey::Space) {
            return Some(HotkeyConflictWarning::ImeShortcut(
                "Ctrl+Space is commonly reserved by IME language switching",
            ));
        }
        if m.shift && !m.ctrl && !m.alt && !m.meta && matches!(self.key, HotkeyKey::Space) {
            return Some(HotkeyConflictWarning::ImeShortcut(
                "Shift+Space is commonly reserved by IME full/half-width toggling",
            ));
        }
        if m.alt && m.shift && !m.ctrl && !m.meta && matches!(self.key, HotkeyKey::Space) {
            return Some(HotkeyConflictWarning::ImeShortcut(
                "Alt+Shift+Space may conflict with IME or window menu shortcuts",
            ));
        }
        // Verve in-app shell & search shortcuts (Ctrl + single key).
        if m.ctrl && !m.alt && !m.meta && !m.shift {
            match self.key {
                HotkeyKey::Digit(1..=5) => {
                    return Some(HotkeyConflictWarning::InAppShortcut(
                        "Ctrl+1..5 switches navigation tabs inside Verve",
                    ));
                }
                HotkeyKey::Letter('B') => {
                    return Some(HotkeyConflictWarning::InAppShortcut(
                        "Ctrl+B toggles the compact navigation bar inside Verve",
                    ));
                }
                HotkeyKey::Letter('K') => {
                    return Some(HotkeyConflictWarning::InAppShortcut(
                        "Ctrl+K opens the command palette inside Verve",
                    ));
                }
                HotkeyKey::Letter('F') => {
                    return Some(HotkeyConflictWarning::InAppShortcut(
                        "Ctrl+F focuses in-app search inside Verve",
                    ));
                }
                _ => {}
            }
        }
        None
    }

    /// Returns the modifier flags of this shortcut.
    pub const fn modifiers(&self) -> HotkeyModifiers {
        self.modifiers
    }

    /// Returns the primary key of this shortcut.
    pub const fn key(&self) -> HotkeyKey {
        self.key
    }

    /// Formats the shortcut in canonical display order (for example `"Ctrl+Alt+V"`).
    pub fn to_canonical_string(&self) -> String {
        self.to_string()
    }
}

impl fmt::Display for HotkeySpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.modifiers.meta {
            f.write_str("Win+")?;
        }
        if self.modifiers.ctrl {
            f.write_str("Ctrl+")?;
        }
        if self.modifiers.alt {
            f.write_str("Alt+")?;
        }
        if self.modifiers.shift {
            f.write_str("Shift+")?;
        }
        write!(f, "{}", self.key)
    }
}

impl FromStr for HotkeySpec {
    type Err = HotkeyParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl Serialize for HotkeySpec {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_canonical_string())
    }
}

impl<'de> Deserialize<'de> for HotkeySpec {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Categorized reason a single hotkey binding failed to register.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HotkeyRegistrationFailureKind {
    /// Another action in the requested binding set already claimed the same shortcut.
    DuplicateShortcut,
    /// Another application or the OS has already registered this shortcut.
    AlreadyRegistered,
    /// Global hotkeys are not supported on the current operating system.
    UnsupportedPlatform,
    /// An underlying OS API error prevented registering the shortcut.
    OsError,
}

/// Structured per-action registration error returned without aborting other bindings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error)]
#[error("failed to register hotkey `{spec}` for `{action}` ({kind:?}): {message}")]
pub struct HotkeyRegistrationError {
    /// Action whose hotkey failed to register.
    pub action: HotkeyAction,
    /// Canonical shortcut that could not be registered.
    pub spec: HotkeySpec,
    /// Categorized failure reason.
    pub kind: HotkeyRegistrationFailureKind,
    /// Human-readable error detail.
    pub message: String,
}

/// Result of applying a full set of hotkey bindings via [`GlobalHotkeyManager::sync_bindings`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeySyncReport {
    /// Currently active registered bindings after synchronization.
    pub registered: BTreeMap<HotkeyAction, HotkeySpec>,
    /// Per-action registration errors encountered during synchronization.
    pub errors: Vec<HotkeyRegistrationError>,
}

impl HotkeySyncReport {
    /// Returns `true` when every requested binding registered without error.
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }

    /// Looks up a registration error for `action`, if any.
    pub fn error_for(&self, action: HotkeyAction) -> Option<&HotkeyRegistrationError> {
        self.errors.iter().find(|err| err.action == action)
    }
}

/// Partitions `bindings` into unique shortcuts (first action in deterministic enum order wins)
/// and structured duplicate-shortcut errors for any conflicting actions.
///
/// Only the Windows global-hotkey backend registers shortcuts today.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn deduplicate_bindings(
    bindings: &BTreeMap<HotkeyAction, HotkeySpec>,
) -> (
    BTreeMap<HotkeyAction, HotkeySpec>,
    Vec<HotkeyRegistrationError>,
) {
    let mut deduped = BTreeMap::new();
    let mut owners: HashMap<HotkeySpec, HotkeyAction> = HashMap::new();
    let mut errors = Vec::new();

    for (&action, &spec) in bindings {
        if let Some(&existing_action) = owners.get(&spec) {
            errors.push(HotkeyRegistrationError {
                action,
                spec,
                kind: HotkeyRegistrationFailureKind::DuplicateShortcut,
                message: format!(
                    "shortcut `{spec}` is already assigned to action `{existing_action}`"
                ),
            });
        } else {
            owners.insert(spec, action);
            deduped.insert(action, spec);
        }
    }

    (deduped, errors)
}

pub use crate::platform::hotkey::GlobalHotkeyManager;

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    use crate::OsEventBus;

    #[test]
    fn parse_and_format_canonical_shortcuts() {
        let cases = [
            ("Ctrl+Alt+V", "Ctrl+Alt+V"),
            ("alt+ctrl+v", "Ctrl+Alt+V"),
            ("  control + shift + p ", "Ctrl+Shift+P"),
            ("win+alt+t", "Win+Alt+T"),
            ("super+opt+f12", "Win+Alt+F12"),
            ("cmd+ctrl+shift+0", "Win+Ctrl+Shift+0"),
            ("ctrl+f1", "Ctrl+F1"),
            ("alt+space", "Alt+Space"),
            ("ctrl+shift+-", "Ctrl+Shift+Minus"),
            ("ctrl+/", "Ctrl+Slash"),
            ("v+alt+ctrl", "Ctrl+Alt+V"),
            ("ctrl+f13", "Ctrl+F13"),
            ("ctrl+alt+f24", "Ctrl+Alt+F24"),
            ("ctrl+numpad5", "Ctrl+Numpad5"),
            ("ctrl+alt+numadd", "Ctrl+Alt+NumpadAdd"),
            ("ctrl+mediaplaypause", "Ctrl+MediaPlayPause"),
            ("ctrl+volumemute", "Ctrl+VolumeMute"),
            ("ctrl+printscreen", "Ctrl+PrintScreen"),
            ("ctrl+pause", "Ctrl+Pause"),
            ("ctrl+scrolllock", "Ctrl+ScrollLock"),
            ("ctrl+esc", "Ctrl+Escape"),
            ("ctrl+plus", "Ctrl+Plus"),
            ("ctrl++", "Ctrl+Plus"),
            ("ctrl+alt++", "Ctrl+Alt+Plus"),
        ];

        for (raw, expected) in cases {
            let spec = HotkeySpec::parse(raw)
                .unwrap_or_else(|err| panic!("expected `{raw}` to parse, got {err}"));
            assert_eq!(spec.to_canonical_string(), expected);

            // Round-trip through Display -> FromStr and serde JSON.
            let reparsed: HotkeySpec = spec.to_canonical_string().parse().unwrap();
            assert_eq!(reparsed, spec);

            let json = serde_json::to_string(&spec).unwrap();
            assert_eq!(json, format!("\"{expected}\""));
            let from_json: HotkeySpec = serde_json::from_str(&json).unwrap();
            assert_eq!(from_json, spec);
        }
    }

    #[test]
    fn parse_rejects_invalid_shortcuts_with_clear_errors() {
        assert_eq!(HotkeySpec::parse(""), Err(HotkeyParseError::Empty));
        assert_eq!(HotkeySpec::parse("   "), Err(HotkeyParseError::Empty));
        assert_eq!(
            HotkeySpec::parse("Ctrl++V"),
            Err(HotkeyParseError::EmptyToken)
        );
        assert_eq!(
            HotkeySpec::parse("+Ctrl+V"),
            Err(HotkeyParseError::EmptyToken)
        );
        assert_eq!(
            HotkeySpec::parse("Ctrl+V+"),
            Err(HotkeyParseError::EmptyToken)
        );
        assert_eq!(
            HotkeySpec::parse("Ctrl+Control+V"),
            Err(HotkeyParseError::DuplicateModifier("Ctrl"))
        );
        assert_eq!(
            HotkeySpec::parse("Win+Super+V"),
            Err(HotkeyParseError::DuplicateModifier("Win"))
        );
        assert_eq!(
            HotkeySpec::parse("Ctrl+Alt"),
            Err(HotkeyParseError::MissingKey)
        );
        assert_eq!(
            HotkeySpec::parse("V"),
            Err(HotkeyParseError::MissingModifier)
        );
        assert_eq!(
            HotkeySpec::parse("F5"),
            Err(HotkeyParseError::MissingModifier)
        );
        assert_eq!(
            HotkeySpec::parse("Ctrl+A+B"),
            Err(HotkeyParseError::MultipleKeys)
        );
        assert_eq!(
            HotkeySpec::parse("Ctrl+F0"),
            Err(HotkeyParseError::UnsupportedToken("F0".into()))
        );
        assert_eq!(
            HotkeySpec::parse("Ctrl+F25"),
            Err(HotkeyParseError::UnsupportedToken("F25".into()))
        );
        assert_eq!(
            HotkeySpec::parse("Ctrl+UnknownKey"),
            Err(HotkeyParseError::UnsupportedToken("UnknownKey".into()))
        );
        assert_eq!(
            HotkeySpec::parse("Ctrl+++"),
            Err(HotkeyParseError::EmptyToken)
        );
        assert_eq!(HotkeySpec::parse("++"), Err(HotkeyParseError::EmptyToken));

        assert_eq!(
            HotkeySpec::new(HotkeyModifiers::default(), HotkeyKey::Letter('V')),
            Err(HotkeyParseError::MissingModifier)
        );
        assert_eq!(
            HotkeySpec::new(
                HotkeyModifiers {
                    ctrl: true,
                    ..Default::default()
                },
                HotkeyKey::Function(25)
            ),
            Err(HotkeyParseError::UnsupportedToken("F25".into()))
        );
    }

    #[test]
    fn conflict_warning_flags_windows_reserved_and_ime_shortcuts() {
        for reserved in [
            "Win+L",
            "Win+D",
            "Win+E",
            "Win+R",
            "Win+V",
            "Ctrl+Alt+Delete",
        ] {
            let spec = HotkeySpec::parse(reserved).unwrap();
            assert!(
                matches!(
                    spec.conflict_warning(),
                    Some(HotkeyConflictWarning::WindowsReserved(_))
                ),
                "expected WindowsReserved warning for {reserved}"
            );
        }
        for ime in ["Ctrl+Space", "Shift+Space", "Win+Space"] {
            let spec = HotkeySpec::parse(ime).unwrap();
            assert!(
                matches!(
                    spec.conflict_warning(),
                    Some(HotkeyConflictWarning::ImeShortcut(_))
                ),
                "expected ImeShortcut warning for {ime}"
            );
        }
        for in_app in [
            "Ctrl+1", "Ctrl+2", "Ctrl+3", "Ctrl+4", "Ctrl+5", "Ctrl+B", "Ctrl+K", "Ctrl+F",
        ] {
            let spec = HotkeySpec::parse(in_app).unwrap();
            assert!(
                matches!(
                    spec.conflict_warning(),
                    Some(HotkeyConflictWarning::InAppShortcut(_))
                ),
                "expected InAppShortcut warning for {in_app}"
            );
        }
        for safe in [
            "Ctrl+Alt+V",
            "Ctrl+Shift+F",
            "Ctrl+6",
            "Ctrl+F13",
            "Ctrl+Plus",
        ] {
            assert_eq!(
                HotkeySpec::parse(safe).unwrap().conflict_warning(),
                None,
                "unexpected conflict warning for {safe}"
            );
        }
    }

    #[test]
    fn deduplicate_bindings_reports_per_action_conflicts_deterministically() {
        let shared = HotkeySpec::parse("Ctrl+Alt+V").unwrap();
        let other = HotkeySpec::parse("Ctrl+Shift+P").unwrap();

        let mut bindings = BTreeMap::new();
        bindings.insert(HotkeyAction::ToggleWindow, shared);
        bindings.insert(HotkeyAction::ToggleSystemProxy, shared);
        bindings.insert(HotkeyAction::ToggleTun, other);

        let (deduped, errors) = deduplicate_bindings(&bindings);
        assert_eq!(deduped.len(), 2);
        assert_eq!(deduped.get(&HotkeyAction::ToggleWindow), Some(&shared));
        assert_eq!(deduped.get(&HotkeyAction::ToggleTun), Some(&other));

        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].action, HotkeyAction::ToggleSystemProxy);
        assert_eq!(errors[0].spec, shared);
        assert_eq!(
            errors[0].kind,
            HotkeyRegistrationFailureKind::DuplicateShortcut
        );
    }

    #[test]
    fn hotkey_action_display_and_from_str_round_trip() {
        for action in HotkeyAction::ALL {
            let rendered = action.to_string();
            let parsed: HotkeyAction = rendered.parse().unwrap();
            assert_eq!(parsed, action);

            let json = serde_json::to_string(&action).unwrap();
            let from_json: HotkeyAction = serde_json::from_str(&json).unwrap();
            assert_eq!(from_json, action);
        }
    }

    #[cfg(windows)]
    fn find_available_test_specs(manager: &GlobalHotkeyManager, count: usize) -> Vec<HotkeySpec> {
        let candidates = [
            "Ctrl+Alt+Shift+F11",
            "Ctrl+Alt+Shift+F10",
            "Ctrl+Alt+Shift+F9",
            "Ctrl+Alt+Shift+F8",
            "Ctrl+Alt+Shift+9",
            "Ctrl+Alt+Shift+8",
            "Ctrl+Alt+Shift+7",
            "Ctrl+Alt+Shift+6",
        ];

        let mut found = Vec::with_capacity(count);
        for raw in candidates {
            if found.len() == count {
                break;
            }
            let spec = HotkeySpec::parse(raw).unwrap();
            if manager.register(HotkeyAction::RestartKernel, spec).is_ok() {
                manager.unregister(HotkeyAction::RestartKernel).unwrap();
                found.push(spec);
            }
        }
        assert_eq!(
            found.len(),
            count,
            "could not find {count} free test hotkeys on this Windows host"
        );
        found
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_hotkey_register_rebind_conflict_dispatch_and_drop_lifecycle() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_HOTKEY};

        let bus1 = OsEventBus::default();
        let mut rx1 = bus1.subscribe();
        let manager1 = GlobalHotkeyManager::new(bus1).expect("manager1 should start");
        assert!(GlobalHotkeyManager::is_supported());

        let specs = find_available_test_specs(&manager1, 2);
        let spec_a = specs[0];
        let spec_b = specs[1];

        // 1. Sync initial bindings (including an intentional duplicate shortcut conflict).
        let mut initial = BTreeMap::new();
        initial.insert(HotkeyAction::ToggleWindow, spec_a);
        initial.insert(HotkeyAction::ToggleSystemProxy, spec_a);
        initial.insert(HotkeyAction::ToggleTun, spec_b);

        let report = manager1
            .sync_bindings(&initial)
            .expect("sync_bindings should succeed");
        assert_eq!(report.registered.len(), 2);
        assert_eq!(
            report.registered.get(&HotkeyAction::ToggleWindow),
            Some(&spec_a)
        );
        assert_eq!(
            report.registered.get(&HotkeyAction::ToggleTun),
            Some(&spec_b)
        );
        let dup_err = report
            .error_for(HotkeyAction::ToggleSystemProxy)
            .expect("duplicate action should be reported");
        assert_eq!(
            dup_err.kind,
            HotkeyRegistrationFailureKind::DuplicateShortcut
        );

        // 2. Verify live swap rebind (A <-> B) without self-conflict.
        let mut swapped = BTreeMap::new();
        swapped.insert(HotkeyAction::ToggleWindow, spec_b);
        swapped.insert(HotkeyAction::ToggleTun, spec_a);
        let swap_report = manager1
            .sync_bindings(&swapped)
            .expect("swapping shortcuts should succeed");
        assert!(
            swap_report.is_ok(),
            "unexpected errors: {:?}",
            swap_report.errors
        );
        assert_eq!(manager1.active_bindings().unwrap(), swapped);

        // 3. Verify WM_HOTKEY on the Win32 message thread emits OsEvent::HotkeyTriggered
        //    and debounces immediate duplicate triggers within ~250ms.
        let tid = manager1.thread_id();
        assert_ne!(tid, 0);
        // SAFETY: Posts synthetic WM_HOTKEY events for the registered ToggleWindow ID to our own
        // test worker thread to verify end-to-end event bus dispatch and trigger debounce.
        let posted = unsafe {
            let ok1 = PostThreadMessageW(
                tid,
                WM_HOTKEY,
                HotkeyAction::ToggleWindow.win32_id() as usize,
                0,
            );
            let _ = PostThreadMessageW(
                tid,
                WM_HOTKEY,
                HotkeyAction::ToggleWindow.win32_id() as usize,
                0,
            );
            ok1
        };
        assert_ne!(posted, 0, "PostThreadMessageW(WM_HOTKEY) should succeed");
        let ev = tokio::time::timeout(std::time::Duration::from_secs(2), rx1.recv())
            .await
            .expect("hotkey event should arrive before timeout")
            .expect("event bus should remain open");
        assert_eq!(
            ev,
            crate::OsEvent::HotkeyTriggered(HotkeyAction::ToggleWindow)
        );
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(120), rx1.recv())
                .await
                .is_err(),
            "duplicate immediate WM_HOTKEY should be debounced"
        );

        // 4. Verify OS-level registration conflict from a second manager reports AlreadyRegistered.
        let bus2 = OsEventBus::default();
        let manager2 = GlobalHotkeyManager::new(bus2).expect("manager2 should start");
        let conflict_err = manager2
            .register(HotkeyAction::CycleProxyMode, spec_b)
            .expect_err("second manager registering same OS hotkey must report conflict");
        assert_eq!(
            conflict_err.kind,
            HotkeyRegistrationFailureKind::AlreadyRegistered
        );

        // 5. Dropping manager1 must unregister its hotkeys and join its thread cleanly, allowing
        //    manager2 to claim spec_b immediately afterward.
        drop(manager1);

        manager2
            .register(HotkeyAction::CycleProxyMode, spec_b)
            .expect("manager2 should acquire spec_b after manager1 dropped");
        assert_eq!(
            manager2
                .active_bindings()
                .unwrap()
                .get(&HotkeyAction::CycleProxyMode),
            Some(&spec_b)
        );

        manager2.unregister_all().unwrap();
        assert!(manager2.active_bindings().unwrap().is_empty());
        manager2.shutdown();
        // Idempotent second shutdown.
        manager2.shutdown();
    }
}
