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
    /// Function key `F1`..=`F12` (stored as `1..=12`).
    Function(u8),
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
            Self::Function(n) if (1..=12).contains(&n) => Ok(Self::Function(n)),
            Self::Function(n) => Err(HotkeyParseError::UnsupportedToken(format!("F{n}"))),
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
            && rest.bytes().all(|b| b.is_ascii_digit())
        {
            return rest
                .parse::<u8>()
                .ok()
                .filter(|n| (1..=12).contains(n))
                .map(Self::Function);
        }

        match lower.as_str() {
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
    pub(crate) fn to_win32_vk(self) -> u32 {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            VK_BACK, VK_DELETE, VK_DOWN, VK_END, VK_F1, VK_HOME, VK_INSERT, VK_LEFT, VK_NEXT,
            VK_OEM_1, VK_OEM_2, VK_OEM_3, VK_OEM_4, VK_OEM_5, VK_OEM_6, VK_OEM_7, VK_OEM_COMMA,
            VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SPACE,
            VK_TAB, VK_UP,
        };

        match self {
            Self::Letter(ch) => u32::from(ch as u8),
            Self::Digit(d) => u32::from(b'0' + d),
            Self::Function(n) => u32::from(VK_F1) + u32::from(n - 1),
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
            Self::Minus => u32::from(VK_OEM_MINUS),
            Self::Equal => u32::from(VK_OEM_PLUS),
            Self::BracketLeft => u32::from(VK_OEM_4),
            Self::BracketRight => u32::from(VK_OEM_6),
            Self::Backslash => u32::from(VK_OEM_5),
            Self::Semicolon => u32::from(VK_OEM_1),
            Self::Quote => u32::from(VK_OEM_7),
            Self::Comma => u32::from(VK_OEM_COMMA),
            Self::Period => u32::from(VK_OEM_PERIOD),
            Self::Slash => u32::from(VK_OEM_2),
            Self::Backquote => u32::from(VK_OEM_3),
        }
    }
}

impl fmt::Display for HotkeyKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Letter(ch) => write!(f, "{ch}"),
            Self::Digit(d) => write!(f, "{d}"),
            Self::Function(n) => write!(f, "F{n}"),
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
    /// or `"Win+Alt+T"`.
    pub fn parse(input: &str) -> Result<Self, HotkeyParseError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(HotkeyParseError::Empty);
        }

        let mut modifiers = HotkeyModifiers::default();
        let mut primary_key: Option<HotkeyKey> = None;

        for raw_token in trimmed.split('+') {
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
fn deduplicate_bindings(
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

#[cfg(windows)]
mod platform {
    use std::collections::BTreeMap;
    use std::sync::Mutex;
    use std::sync::mpsc::{self, Sender, SyncSender};
    use std::thread::JoinHandle;

    use windows_sys::Win32::Foundation::{ERROR_HOTKEY_ALREADY_REGISTERED, GetLastError};
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, WM_HOTKEY,
    };

    use super::{
        HotkeyAction, HotkeyRegistrationError, HotkeyRegistrationFailureKind, HotkeySpec,
        HotkeySyncReport, deduplicate_bindings,
    };
    use crate::{OsEvent, OsEventBus, SysError};

    const WM_APP_COMMAND: u32 = 0x8001;
    const WM_APP_QUIT: u32 = 0x8002;

    enum WorkerCommand {
        SyncBindings {
            bindings: BTreeMap<HotkeyAction, HotkeySpec>,
            reply: SyncSender<HotkeySyncReport>,
        },
        Register {
            action: HotkeyAction,
            spec: HotkeySpec,
            reply: SyncSender<Result<(), HotkeyRegistrationError>>,
        },
        Unregister {
            action: HotkeyAction,
            reply: SyncSender<()>,
        },
        UnregisterAll {
            reply: SyncSender<()>,
        },
        ActiveBindings {
            reply: SyncSender<BTreeMap<HotkeyAction, HotkeySpec>>,
        },
        Shutdown {
            reply: SyncSender<()>,
        },
    }

    struct ActiveHotkeysGuard {
        active: BTreeMap<HotkeyAction, HotkeySpec>,
    }

    impl ActiveHotkeysGuard {
        fn new() -> Self {
            Self {
                active: BTreeMap::new(),
            }
        }

        fn unregister_action(&mut self, action: HotkeyAction) {
            if self.active.remove(&action).is_some() {
                // SAFETY: Unregisters a thread-owned hotkey created on this exact thread.
                unsafe {
                    UnregisterHotKey(std::ptr::null_mut(), action.win32_id());
                }
            }
        }

        fn unregister_all(&mut self) {
            let actions: Vec<HotkeyAction> = self.active.keys().copied().collect();
            for action in actions {
                self.unregister_action(action);
            }
        }

        fn register_win32(
            &mut self,
            action: HotkeyAction,
            spec: HotkeySpec,
        ) -> Result<(), HotkeyRegistrationError> {
            let modifiers = spec.modifiers().to_win32_flags();
            let vk = spec.key().to_win32_vk();
            // SAFETY: RegisterHotKey with a null HWND associates the hotkey with the current
            // dedicated message-loop thread.
            let ok =
                unsafe { RegisterHotKey(std::ptr::null_mut(), action.win32_id(), modifiers, vk) };
            if ok != 0 {
                self.active.insert(action, spec);
                Ok(())
            } else {
                // SAFETY: Retrieves the Win32 error code immediately after RegisterHotKey failure.
                let code = unsafe { GetLastError() };
                let kind = if code == ERROR_HOTKEY_ALREADY_REGISTERED {
                    HotkeyRegistrationFailureKind::AlreadyRegistered
                } else {
                    HotkeyRegistrationFailureKind::OsError
                };
                let os_err = std::io::Error::from_raw_os_error(code as i32);
                Err(HotkeyRegistrationError {
                    action,
                    spec,
                    kind,
                    message: format!("RegisterHotKey failed (Win32 error {code}): {os_err}"),
                })
            }
        }

        fn sync_bindings(
            &mut self,
            desired: &BTreeMap<HotkeyAction, HotkeySpec>,
        ) -> HotkeySyncReport {
            let (deduped, mut errors) = deduplicate_bindings(desired);

            // Step 1: Unregister removed or changed bindings first so swapped shortcuts do not
            // conflict with each other inside the same sync call.
            let to_remove: Vec<HotkeyAction> = self
                .active
                .iter()
                .filter(|(action, current)| deduped.get(action) != Some(*current))
                .map(|(action, _)| *action)
                .collect();
            for action in to_remove {
                self.unregister_action(action);
            }

            // Step 2: Register newly added or updated bindings, collecting per-action errors.
            for (action, spec) in deduped {
                if self.active.get(&action) == Some(&spec) {
                    continue;
                }
                if let Err(err) = self.register_win32(action, spec) {
                    errors.push(err);
                }
            }

            HotkeySyncReport {
                registered: self.active.clone(),
                errors,
            }
        }

        fn register_single(
            &mut self,
            action: HotkeyAction,
            spec: HotkeySpec,
        ) -> Result<(), HotkeyRegistrationError> {
            if self.active.get(&action) == Some(&spec) {
                return Ok(());
            }

            if let Some((&other_action, _)) =
                self.active
                    .iter()
                    .find(|&(&existing_action, &existing_spec)| {
                        existing_action != action && existing_spec == spec
                    })
            {
                return Err(HotkeyRegistrationError {
                    action,
                    spec,
                    kind: HotkeyRegistrationFailureKind::DuplicateShortcut,
                    message: format!(
                        "shortcut `{spec}` is already assigned to action `{other_action}`"
                    ),
                });
            }

            let previous = self.active.get(&action).copied();
            if previous.is_some() {
                self.unregister_action(action);
            }

            match self.register_win32(action, spec) {
                Ok(()) => Ok(()),
                Err(err) => {
                    if let Some(prev_spec) = previous {
                        let _ = self.register_win32(action, prev_spec);
                    }
                    Err(err)
                }
            }
        }
    }

    impl Drop for ActiveHotkeysGuard {
        fn drop(&mut self) {
            self.unregister_all();
        }
    }

    struct WorkerState {
        thread_id: u32,
        cmd_tx: Option<Sender<WorkerCommand>>,
        worker: Option<JoinHandle<()>>,
    }

    /// Global hotkey manager backed by a dedicated Win32 message-only thread.
    ///
    /// Automatically unregisters all active hotkeys and joins its background thread on [`Drop`].
    pub struct GlobalHotkeyManager {
        state: Mutex<WorkerState>,
    }

    impl std::fmt::Debug for GlobalHotkeyManager {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            let tid = self.state.lock().map(|guard| guard.thread_id).unwrap_or(0);
            f.debug_struct("GlobalHotkeyManager")
                .field("thread_id", &tid)
                .finish_non_exhaustive()
        }
    }

    impl GlobalHotkeyManager {
        /// Returns `true` on Windows where native global hotkey registration is supported.
        pub const fn is_supported() -> bool {
            true
        }

        /// Starts a dedicated Win32 hotkey message-loop thread that emits
        /// [`OsEvent::HotkeyTriggered`] on `bus`.
        pub fn new(bus: OsEventBus) -> Result<Self, SysError> {
            let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCommand>();
            let (init_tx, init_rx) = mpsc::sync_channel::<u32>(1);

            let worker = std::thread::Builder::new()
                .name("verve-hotkey-win32".into())
                .spawn(move || {
                    // SAFETY: PeekMessageW initializes this thread's Win32 message queue before
                    // sharing the thread ID with the caller so PostThreadMessageW cannot race.
                    let mut msg: MSG = unsafe { std::mem::zeroed() };
                    unsafe {
                        PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
                    }
                    let tid = unsafe { GetCurrentThreadId() };
                    let _ = init_tx.send(tid);

                    let mut guard = ActiveHotkeysGuard::new();

                    // SAFETY: Standard Win32 thread message loop for WM_HOTKEY and control signals.
                    while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
                        match msg.message {
                            WM_HOTKEY => {
                                let id = msg.wParam as i32;
                                if let Some(action) = HotkeyAction::from_win32_id(id)
                                    && guard.active.contains_key(&action)
                                {
                                    bus.emit(OsEvent::HotkeyTriggered(action));
                                }
                            }
                            WM_APP_COMMAND => {
                                let mut should_exit = false;
                                while let Ok(cmd) = cmd_rx.try_recv() {
                                    match cmd {
                                        WorkerCommand::SyncBindings { bindings, reply } => {
                                            let report = guard.sync_bindings(&bindings);
                                            let _ = reply.send(report);
                                        }
                                        WorkerCommand::Register {
                                            action,
                                            spec,
                                            reply,
                                        } => {
                                            let res = guard.register_single(action, spec);
                                            let _ = reply.send(res);
                                        }
                                        WorkerCommand::Unregister { action, reply } => {
                                            guard.unregister_action(action);
                                            let _ = reply.send(());
                                        }
                                        WorkerCommand::UnregisterAll { reply } => {
                                            guard.unregister_all();
                                            let _ = reply.send(());
                                        }
                                        WorkerCommand::ActiveBindings { reply } => {
                                            let _ = reply.send(guard.active.clone());
                                        }
                                        WorkerCommand::Shutdown { reply } => {
                                            guard.unregister_all();
                                            let _ = reply.send(());
                                            should_exit = true;
                                            break;
                                        }
                                    }
                                }
                                if should_exit {
                                    break;
                                }
                            }
                            WM_APP_QUIT => break,
                            _ => {}
                        }
                    }

                    // ActiveHotkeysGuard::drop ensures any remaining hotkeys are unregistered.
                })?;

            let thread_id = init_rx.recv().map_err(|_| {
                SysError::Hotkey("hotkey thread terminated before initialization".into())
            })?;

            Ok(Self {
                state: Mutex::new(WorkerState {
                    thread_id,
                    cmd_tx: Some(cmd_tx),
                    worker: Some(worker),
                }),
            })
        }

        fn send_command<T>(
            &self,
            build: impl FnOnce(SyncSender<T>) -> WorkerCommand,
        ) -> Result<T, SysError> {
            let guard = self
                .state
                .lock()
                .map_err(|_| SysError::Hotkey("hotkey manager state lock poisoned".into()))?;
            let tx = guard
                .cmd_tx
                .as_ref()
                .ok_or_else(|| SysError::Hotkey("hotkey manager has been shut down".into()))?;
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            tx.send(build(reply_tx)).map_err(|_| {
                SysError::Hotkey("hotkey worker thread is no longer running".into())
            })?;

            // SAFETY: Posts a wake-up message to the live worker thread's Win32 message queue.
            let posted = unsafe { PostThreadMessageW(guard.thread_id, WM_APP_COMMAND, 0, 0) };
            if posted == 0 {
                return Err(SysError::Io(std::io::Error::last_os_error()));
            }

            reply_rx
                .recv()
                .map_err(|_| SysError::Hotkey("hotkey worker exited before replying".into()))
        }

        /// Replaces the active global hotkey set with `bindings`, handling rebinding and
        /// per-action conflicts cleanly without aborting unrelated valid bindings.
        pub fn sync_bindings(
            &self,
            bindings: &BTreeMap<HotkeyAction, HotkeySpec>,
        ) -> Result<HotkeySyncReport, SysError> {
            let cloned = bindings.clone();
            self.send_command(|reply| WorkerCommand::SyncBindings {
                bindings: cloned,
                reply,
            })
        }

        /// Registers or rebinds a single `action` to `spec`.
        ///
        /// If `action` was already bound and the new registration fails, the previous binding
        /// is restored on a best-effort basis.
        pub fn register(
            &self,
            action: HotkeyAction,
            spec: HotkeySpec,
        ) -> Result<(), HotkeyRegistrationError> {
            match self.send_command(|reply| WorkerCommand::Register {
                action,
                spec,
                reply,
            }) {
                Ok(result) => result,
                Err(err) => Err(HotkeyRegistrationError {
                    action,
                    spec,
                    kind: HotkeyRegistrationFailureKind::OsError,
                    message: err.to_string(),
                }),
            }
        }

        /// Unregisters `action` if it is currently registered.
        pub fn unregister(&self, action: HotkeyAction) -> Result<(), SysError> {
            self.send_command(|reply| WorkerCommand::Unregister { action, reply })
        }

        /// Unregisters all currently active hotkeys while keeping the manager alive.
        pub fn unregister_all(&self) -> Result<(), SysError> {
            self.send_command(|reply| WorkerCommand::UnregisterAll { reply })
        }

        /// Returns a snapshot of all currently registered bindings.
        pub fn active_bindings(&self) -> Result<BTreeMap<HotkeyAction, HotkeySpec>, SysError> {
            self.send_command(|reply| WorkerCommand::ActiveBindings { reply })
        }

        /// Gracefully unregisters all hotkeys and stops the Win32 message-loop thread.
        ///
        /// Calling `shutdown` more than once is a harmless no-op.
        pub fn shutdown(&self) {
            let (thread_id, cmd_tx, worker) = match self.state.lock() {
                Ok(mut guard) => (guard.thread_id, guard.cmd_tx.take(), guard.worker.take()),
                Err(_) => return,
            };

            if let Some(tx) = cmd_tx {
                let (reply_tx, reply_rx) = mpsc::sync_channel(1);
                if tx.send(WorkerCommand::Shutdown { reply: reply_tx }).is_ok() {
                    // SAFETY: Signals the worker message loop to drain the shutdown command.
                    let posted = unsafe { PostThreadMessageW(thread_id, WM_APP_COMMAND, 0, 0) };
                    if posted != 0 {
                        let _ = reply_rx.recv();
                    }
                } else {
                    // SAFETY: Fallback quit signal if command channel already closed.
                    unsafe {
                        PostThreadMessageW(thread_id, WM_APP_QUIT, 0, 0);
                    }
                }
            }

            if let Some(handle) = worker
                && std::thread::current().id() != handle.thread().id()
            {
                let _ = handle.join();
            }
        }

        #[cfg(test)]
        pub(crate) fn thread_id(&self) -> u32 {
            self.state.lock().map(|guard| guard.thread_id).unwrap_or(0)
        }
    }

    impl Drop for GlobalHotkeyManager {
        fn drop(&mut self) {
            self.shutdown();
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use std::collections::BTreeMap;

    use super::{
        HotkeyAction, HotkeyRegistrationError, HotkeyRegistrationFailureKind, HotkeySpec,
        HotkeySyncReport,
    };
    use crate::{OsEventBus, SysError};

    const UNSUPPORTED_MESSAGE: &str = "global hotkeys are currently only supported on Windows";

    /// No-op global hotkey manager stub for non-Windows platforms.
    #[derive(Debug, Default)]
    pub struct GlobalHotkeyManager;

    impl GlobalHotkeyManager {
        /// Returns `false` on non-Windows platforms.
        pub const fn is_supported() -> bool {
            false
        }

        /// Creates a no-op hotkey manager stub.
        pub fn new(_bus: OsEventBus) -> Result<Self, SysError> {
            Ok(Self)
        }

        /// Reports [`HotkeyRegistrationFailureKind::UnsupportedPlatform`] for every requested binding.
        pub fn sync_bindings(
            &self,
            bindings: &BTreeMap<HotkeyAction, HotkeySpec>,
        ) -> Result<HotkeySyncReport, SysError> {
            let errors = bindings
                .iter()
                .map(|(&action, &spec)| HotkeyRegistrationError {
                    action,
                    spec,
                    kind: HotkeyRegistrationFailureKind::UnsupportedPlatform,
                    message: UNSUPPORTED_MESSAGE.to_owned(),
                })
                .collect();
            Ok(HotkeySyncReport {
                registered: BTreeMap::new(),
                errors,
            })
        }

        /// Reports [`HotkeyRegistrationFailureKind::UnsupportedPlatform`].
        pub fn register(
            &self,
            action: HotkeyAction,
            spec: HotkeySpec,
        ) -> Result<(), HotkeyRegistrationError> {
            Err(HotkeyRegistrationError {
                action,
                spec,
                kind: HotkeyRegistrationFailureKind::UnsupportedPlatform,
                message: UNSUPPORTED_MESSAGE.to_owned(),
            })
        }

        /// No-op on non-Windows platforms.
        pub fn unregister(&self, _action: HotkeyAction) -> Result<(), SysError> {
            Ok(())
        }

        /// No-op on non-Windows platforms.
        pub fn unregister_all(&self) -> Result<(), SysError> {
            Ok(())
        }

        /// Always returns an empty binding map on non-Windows platforms.
        pub fn active_bindings(&self) -> Result<BTreeMap<HotkeyAction, HotkeySpec>, SysError> {
            Ok(BTreeMap::new())
        }

        /// No-op on non-Windows platforms.
        pub fn shutdown(&self) {}
    }
}

pub use platform::GlobalHotkeyManager;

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
            HotkeySpec::parse("Ctrl+F13"),
            Err(HotkeyParseError::UnsupportedToken("F13".into()))
        );
        assert_eq!(
            HotkeySpec::parse("Ctrl+UnknownKey"),
            Err(HotkeyParseError::UnsupportedToken("UnknownKey".into()))
        );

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
                HotkeyKey::Function(13)
            ),
            Err(HotkeyParseError::UnsupportedToken("F13".into()))
        );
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

        // 3. Verify WM_HOTKEY on the Win32 message thread emits OsEvent::HotkeyTriggered.
        let tid = manager1.thread_id();
        assert_ne!(tid, 0);
        // SAFETY: Posts a synthetic WM_HOTKEY for the registered ToggleWindow ID to our own
        // test worker thread to verify end-to-end event bus dispatch.
        let posted = unsafe {
            PostThreadMessageW(
                tid,
                WM_HOTKEY,
                HotkeyAction::ToggleWindow.win32_id() as usize,
                0,
            )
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
