//! Windows global hotkey manager backed by a dedicated Win32 `RegisterHotKey` thread
//! with trigger debounce and lock-free command reply waits.

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::sync::mpsc::{self, Sender, SyncSender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{ERROR_HOTKEY_ALREADY_REGISTERED, GetLastError};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, WM_HOTKEY,
};

use crate::hotkey::{
    HotkeyAction, HotkeyRegistrationError, HotkeyRegistrationFailureKind, HotkeySpec,
    HotkeySyncReport, deduplicate_bindings,
};
use crate::{OsEvent, OsEventBus, SysError};

const WM_APP_COMMAND: u32 = 0x8001;
const WM_APP_QUIT: u32 = 0x8002;

/// Minimum interval between consecutive dispatches of the same hotkey action.
const HOTKEY_TRIGGER_DEBOUNCE: Duration = Duration::from_millis(250);

/// Maximum time callers wait for the Win32 hotkey worker to reply to a control command.
const COMMAND_REPLY_TIMEOUT: Duration = Duration::from_secs(3);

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
        let ok = unsafe { RegisterHotKey(std::ptr::null_mut(), action.win32_id(), modifiers, vk) };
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

    fn sync_bindings(&mut self, desired: &BTreeMap<HotkeyAction, HotkeySpec>) -> HotkeySyncReport {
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
        let tid = self
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .thread_id;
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
                let mut last_triggered: HashMap<HotkeyAction, Instant> = HashMap::new();

                // SAFETY: Standard Win32 thread message loop for WM_HOTKEY and control signals.
                while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
                    match msg.message {
                        WM_HOTKEY => {
                            let id = msg.wParam as i32;
                            if let Some(action) = HotkeyAction::from_win32_id(id)
                                && guard.active.contains_key(&action)
                            {
                                let now = Instant::now();
                                let debounced = last_triggered.get(&action).is_some_and(|prev| {
                                    now.duration_since(*prev) < HOTKEY_TRIGGER_DEBOUNCE
                                });
                                if !debounced {
                                    last_triggered.insert(action, now);
                                    bus.emit(OsEvent::HotkeyTriggered(action));
                                }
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
        // Release `self.state` lock BEFORE blocking on `reply_rx` so a slow or wedged worker
        // thread can never block concurrent callers or `shutdown()`.
        let (thread_id, tx) = {
            let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let tx = guard
                .cmd_tx
                .clone()
                .ok_or_else(|| SysError::Hotkey("hotkey manager has been shut down".into()))?;
            (guard.thread_id, tx)
        };

        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        tx.send(build(reply_tx))
            .map_err(|_| SysError::Hotkey("hotkey worker thread is no longer running".into()))?;

        // SAFETY: Posts a wake-up message to the live worker thread's Win32 message queue.
        let posted = unsafe { PostThreadMessageW(thread_id, WM_APP_COMMAND, 0, 0) };
        if posted == 0 {
            return Err(SysError::Io(std::io::Error::last_os_error()));
        }

        reply_rx
            .recv_timeout(COMMAND_REPLY_TIMEOUT)
            .map_err(|err| match err {
                mpsc::RecvTimeoutError::Timeout => {
                    SysError::Hotkey("timed out waiting for hotkey worker reply".into())
                }
                mpsc::RecvTimeoutError::Disconnected => {
                    SysError::Hotkey("hotkey worker exited before replying".into())
                }
            })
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
    pub fn shutdown(&self) {
        let (thread_id, cmd_tx, worker) = {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            (guard.thread_id, guard.cmd_tx.take(), guard.worker.take())
        };

        if let Some(tx) = cmd_tx {
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            if tx.send(WorkerCommand::Shutdown { reply: reply_tx }).is_ok() {
                // SAFETY: Signals the worker message loop to drain the shutdown command.
                let posted = unsafe { PostThreadMessageW(thread_id, WM_APP_COMMAND, 0, 0) };
                if posted != 0 {
                    let _ = reply_rx.recv_timeout(COMMAND_REPLY_TIMEOUT);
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
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .thread_id
    }
}

impl Drop for GlobalHotkeyManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}
