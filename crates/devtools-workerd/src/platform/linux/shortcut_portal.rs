//! Linux 全局快捷键后端：Wayland 走 XDG GlobalShortcuts portal，X11 复用 global-hotkey。

use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::str::FromStr;
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;

use ashpd::desktop::global_shortcuts::{
    BindShortcutsOptions, GlobalShortcuts, ListShortcutsOptions, NewShortcut,
};
use ashpd::desktop::{CreateSessionOptions, Session};
use ashpd::AppID;
use futures::StreamExt;
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use tokio::sync::mpsc as tokio_mpsc;
use tokio::time::Instant;

type ShortcutEventHandler = Arc<dyn Fn(GlobalHotKeyEvent) + Send + Sync>;
type PortalDoneCallback = Box<dyn FnOnce(Result<(), String>) + Send>;

/// Linux 全局快捷键后端；Wayland 使用 Portal，X11 复用 global-hotkey。
pub struct GlobalShortcutBackend {
    inner: GlobalShortcutBackendInner,
}

enum GlobalShortcutBackendInner {
    Portal(PortalShortcutBackend),
    X11 {
        manager: GlobalHotKeyManager,
        registered: Vec<HotKey>,
    },
}

impl GlobalShortcutBackend {
    pub fn new(
        handler: impl Fn(GlobalHotKeyEvent) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let handler: ShortcutEventHandler = Arc::new(handler);
        let inner = if use_wayland_shortcut_portal() {
            GlobalShortcutBackendInner::Portal(PortalShortcutBackend::new(handler)?)
        } else {
            let library_handler = Arc::clone(&handler);
            GlobalHotKeyEvent::set_event_handler(Some(move |event| library_handler(event)));
            GlobalShortcutBackendInner::X11 {
                manager: GlobalHotKeyManager::new().map_err(|error| error.to_string())?,
                registered: Vec::new(),
            }
        };
        Ok(Self { inner })
    }

    pub fn is_async(&self) -> bool {
        matches!(self.inner, GlobalShortcutBackendInner::Portal(_))
    }

    pub fn replace(&mut self, next: &[HotKey]) -> Result<(), String> {
        match &mut self.inner {
            GlobalShortcutBackendInner::Portal(manager) => {
                let (sender, receiver) = mpsc::sync_channel(1);
                manager.replace_async(
                    next.to_vec(),
                    Box::new(move |result| {
                        let _ = sender.send(result);
                    }),
                )?;
                receiver
                    .recv_timeout(PORTAL_REPLY_TIMEOUT + Duration::from_secs(2))
                    .map_err(|_| {
                        "timed out waiting for the global shortcuts portal response".to_owned()
                    })?
            }
            GlobalShortcutBackendInner::X11 {
                manager,
                registered,
            } => replace_library_hotkeys(manager, registered, next),
        }
    }

    pub fn replace_async(
        &mut self,
        next: Vec<HotKey>,
        on_done: Box<dyn FnOnce(Result<(), String>) + Send>,
    ) -> Result<(), String> {
        match &mut self.inner {
            GlobalShortcutBackendInner::Portal(manager) => manager.replace_async(next, on_done),
            GlobalShortcutBackendInner::X11 {
                manager,
                registered,
            } => {
                let result = replace_library_hotkeys(manager, registered, &next);
                on_done(result);
                Ok(())
            }
        }
    }
}

fn use_wayland_shortcut_portal() -> bool {
    std::env::var("WAYLAND_DISPLAY").is_ok_and(|value| !value.is_empty())
        && !std::env::var("GDK_BACKEND").ok().is_some_and(|value| {
            value
                .split(',')
                .map(str::trim)
                .find(|item| !item.is_empty())
                .is_some_and(|first| first.eq_ignore_ascii_case("x11"))
        })
}

fn replace_library_hotkeys(
    manager: &GlobalHotKeyManager,
    registered: &mut Vec<HotKey>,
    next: &[HotKey],
) -> Result<(), String> {
    if next == registered {
        return Ok(());
    }
    let previous = registered.clone();
    if !previous.is_empty() {
        manager
            .unregister_all(&previous)
            .map_err(|error| error.to_string())?;
    }
    if !next.is_empty() {
        if let Err(error) = manager.register_all(next) {
            if !previous.is_empty() {
                let _ = manager.register_all(&previous);
            }
            return Err(error.to_string());
        }
    }
    *registered = next.to_vec();
    Ok(())
}

/// portal 线程启动（连接 D-Bus、建代理）的等待上限；挂死时避免启动流程永久卡住。
const PORTAL_STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
/// 绑定快捷键的等待上限；需覆盖 KDE 首次绑定的系统授权对话框（用户手动确认）。
const PORTAL_REPLY_TIMEOUT: Duration = Duration::from_secs(60);

struct PortalShortcutBackend {
    sender: tokio_mpsc::UnboundedSender<PortalShortcutCommand>,
}

enum PortalShortcutCommand {
    Replace {
        hotkeys: Vec<HotKey>,
        on_done: Box<dyn FnOnce(Result<(), String>) + Send>,
    },
    Shutdown,
}

struct ActivePortalShortcutSession {
    session: Arc<Session<GlobalShortcuts>>,
    path: String,
}

impl PortalShortcutBackend {
    fn new(handler: ShortcutEventHandler) -> Result<Self, String> {
        let (sender, receiver) = tokio_mpsc::unbounded_channel();
        let (ready_sender, ready_receiver) = mpsc::sync_channel(1);
        thread::spawn(move || run_portal_shortcut_thread(receiver, handler, ready_sender));
        ready_receiver
            .recv_timeout(PORTAL_STARTUP_TIMEOUT)
            .map_err(|_| "global shortcuts portal thread stopped during startup".to_owned())??;
        Ok(Self { sender })
    }

    fn replace_async(
        &self,
        hotkeys: Vec<HotKey>,
        on_done: Box<dyn FnOnce(Result<(), String>) + Send>,
    ) -> Result<(), String> {
        self.sender
            .send(PortalShortcutCommand::Replace { hotkeys, on_done })
            .map_err(|_| "global shortcuts portal thread is unavailable".to_owned())
    }
}

impl Drop for PortalShortcutBackend {
    fn drop(&mut self) {
        let _ = self.sender.send(PortalShortcutCommand::Shutdown);
    }
}

fn run_portal_shortcut_thread(
    receiver: tokio_mpsc::UnboundedReceiver<PortalShortcutCommand>,
    handler: ShortcutEventHandler,
    ready: mpsc::SyncSender<Result<(), String>>,
) {
    // 仅处理单个 D-Bus portal 会话，使用 current_thread 运行时避免创建多余线程池。
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            let _ = ready.send(Err(format!(
                "failed to create global shortcuts runtime: {error}"
            )));
            return;
        }
    };
    runtime.block_on(run_portal_shortcut_loop(receiver, handler, ready));
}

struct PendingPortalBind {
    future: Pin<Box<dyn Future<Output = Result<Option<ActivePortalShortcutSession>, String>>>>,
    created_session: Rc<RefCell<Option<Arc<Session<GlobalShortcuts>>>>>,
    on_done: Option<PortalDoneCallback>,
}

async fn run_portal_shortcut_loop(
    mut receiver: tokio_mpsc::UnboundedReceiver<PortalShortcutCommand>,
    handler: ShortcutEventHandler,
    ready: mpsc::SyncSender<Result<(), String>>,
) {
    if let Ok(app_id) = AppID::from_str("org.loveyu.DevTools") {
        if let Err(error) = ashpd::register_host_app(app_id).await {
            eprintln!("devtools-workerd: failed to register portal app id: {error}");
        }
    }
    let proxy = match GlobalShortcuts::new().await {
        Ok(proxy) => Arc::new(proxy),
        Err(error) => {
            let _ = ready.send(Err(format!(
                "failed to start global shortcuts portal proxy: {error}"
            )));
            return;
        }
    };
    let mut activated = match proxy.receive_activated().await {
        Ok(stream) => stream,
        Err(error) => {
            let _ = ready.send(Err(format!(
                "failed to receive global shortcut activation events: {error}"
            )));
            return;
        }
    };
    let mut deactivated = match proxy.receive_deactivated().await {
        Ok(stream) => stream,
        Err(error) => {
            let _ = ready.send(Err(format!(
                "failed to receive global shortcut deactivation events: {error}"
            )));
            return;
        }
    };
    if ready.send(Ok(())).is_err() {
        return;
    }

    let mut active_session: Option<ActivePortalShortcutSession> = None;
    let mut pending_bind: Option<PendingPortalBind> = None;
    loop {
        tokio::select! {
            command = receiver.recv() => match command {
                Some(PortalShortcutCommand::Replace { hotkeys, on_done }) => {
                    cancel_pending_bind(&mut pending_bind).await;
                    if hotkeys.is_empty() {
                        if let Some(previous) = active_session.take() {
                            let _ = tokio::time::timeout(
                                Duration::from_secs(5),
                                previous.session.close(),
                            )
                            .await;
                        }
                        on_done(Ok(()));
                    } else {
                        let created_session = Rc::new(RefCell::new(None));
                        let bind_proxy = Arc::clone(&proxy);
                        let slot = Rc::clone(&created_session);
                        pending_bind = Some(PendingPortalBind {
                            future: Box::pin(bind_new_portal_session(bind_proxy, hotkeys, slot)),
                            created_session,
                            on_done: Some(on_done),
                        });
                    }
                }
                Some(PortalShortcutCommand::Shutdown) | None => break,
            },
            result = async {
                match pending_bind.as_mut() {
                    Some(pending) => pending.future.as_mut().await,
                    None => std::future::pending().await,
                }
            }, if pending_bind.is_some() => {
                if let Some(mut finished) = pending_bind.take() {
                    match result {
                        Ok(Some(new_session)) => {
                            if let Some(previous) = active_session.replace(new_session) {
                                let _ = tokio::time::timeout(
                                    Duration::from_secs(5),
                                    previous.session.close(),
                                )
                                .await;
                            }
                            if let Some(on_done) = finished.on_done.take() {
                                on_done(Ok(()));
                            }
                        }
                        Ok(None) => {
                            if let Some(on_done) = finished.on_done.take() {
                                on_done(Ok(()));
                            }
                        }
                        Err(error) => {
                            if let Some(on_done) = finished.on_done.take() {
                                on_done(Err(error));
                            }
                        }
                    }
                }
            },
            event = activated.next() => match event {
                Some(event) => dispatch_portal_shortcut_event(
                    active_session.as_ref(),
                    event.session_handle().as_str(),
                    event.shortcut_id(),
                    HotKeyState::Pressed,
                    &handler,
                ),
                None => break,
            },
            event = deactivated.next() => match event {
                Some(event) => dispatch_portal_shortcut_event(
                    active_session.as_ref(),
                    event.session_handle().as_str(),
                    event.shortcut_id(),
                    HotKeyState::Released,
                    &handler,
                ),
                None => break,
            },
        }
    }
    cancel_pending_bind(&mut pending_bind).await;
    if let Some(active) = active_session {
        let _ = tokio::time::timeout(Duration::from_secs(5), active.session.close()).await;
    }
}

async fn cancel_pending_bind(pending_bind: &mut Option<PendingPortalBind>) {
    if let Some(mut previous) = pending_bind.take() {
        // 先销毁正在等待的绑定 future，再关闭其可能已创建的临时会话，避免孤儿会话与弹窗残留。
        drop(previous.future);
        let pending_session = previous.created_session.borrow_mut().take();
        if let Some(session) = pending_session {
            let _ = tokio::time::timeout(Duration::from_secs(5), session.close()).await;
        }
        if let Some(on_done) = previous.on_done.take() {
            on_done(Err("global shortcuts update superseded".to_owned()));
        }
    }
}

async fn bind_new_portal_session(
    proxy: Arc<GlobalShortcuts>,
    hotkeys: Vec<HotKey>,
    created_slot: Rc<RefCell<Option<Arc<Session<GlobalShortcuts>>>>>,
) -> Result<Option<ActivePortalShortcutSession>, String> {
    // 整次建会话 + 绑定共享单一 deadline，避免分段超时相加超过同步调用方等待上限。
    let deadline = Instant::now() + PORTAL_REPLY_TIMEOUT;

    let session = tokio::time::timeout_at(
        deadline,
        proxy.create_session(CreateSessionOptions::default()),
    )
    .await
    .map_err(|_| "timed out creating global shortcuts session".to_owned())?
    .map_err(|error| format!("failed to create global shortcuts session: {error}"))?;
    let session = Arc::new(session);

    let path = match serde_json::to_value(session.as_ref())
        .map_err(|error| format!("failed to serialize global shortcuts session: {error}"))
        .and_then(|value| {
            value
                .as_str()
                .map(ToOwned::to_owned)
                .ok_or_else(|| "global shortcuts session path is not a string".to_owned())
        }) {
        Ok(path) => path,
        Err(error) => {
            let _ = tokio::time::timeout(Duration::from_secs(5), session.close()).await;
            return Err(error);
        }
    };

    let shortcuts = hotkeys
        .iter()
        .map(|hotkey| {
            NewShortcut::new(hotkey.id().to_string(), hotkey.into_string())
                .preferred_trigger(hotkey_to_wayland_trigger(*hotkey).as_deref())
        })
        .collect::<Vec<_>>();

    // 保留句柄副本以便外部取消该 future 时能够显式关闭临时 Portal 会话。
    *created_slot.borrow_mut() = Some(Arc::clone(&session));

    // 先静默查询 Portal 已持久化的快捷键：KDE Plasma 6 会在 CreateSession 时自动恢复
    // kglobalshortcutsrc 中已授权的绑定；若目标快捷键全部已存在且有效，则无需再调用
    // BindShortcuts，避免每次启动/重启反复弹出系统快捷键授权设置框。
    if let Ok(Ok(list_request)) = tokio::time::timeout_at(
        deadline,
        proxy.list_shortcuts(session.as_ref(), ListShortcutsOptions::default()),
    )
    .await
    {
        if let Ok(listed) = list_request.response() {
            let existing = listed
                .shortcuts()
                .iter()
                .map(|shortcut| (shortcut.id(), shortcut.trigger_description()))
                .collect::<Vec<_>>();
            if portal_shortcuts_already_bound(&existing, &hotkeys) {
                let _ = created_slot.borrow_mut().take();
                return Ok(Some(ActivePortalShortcutSession { session, path }));
            }
        }
    }

    let bind_outcome = tokio::time::timeout_at(
        deadline,
        proxy.bind_shortcuts(
            session.as_ref(),
            &shortcuts,
            None,
            BindShortcutsOptions::default(),
        ),
    )
    .await;

    let request = match bind_outcome {
        Ok(Ok(request)) => request,
        Ok(Err(error)) => {
            let _ = created_slot.borrow_mut().take();
            let _ = tokio::time::timeout(Duration::from_secs(5), session.close()).await;
            return Err(format!("failed to bind global shortcuts: {error}"));
        }
        Err(_) => {
            let _ = created_slot.borrow_mut().take();
            let _ = tokio::time::timeout(Duration::from_secs(5), session.close()).await;
            return Err("timed out waiting for the global shortcuts portal response".to_owned());
        }
    };

    if let Err(error) = request.response() {
        let _ = created_slot.borrow_mut().take();
        let _ = tokio::time::timeout(Duration::from_secs(5), session.close()).await;
        return Err(format!("global shortcuts request was rejected: {error}"));
    }

    let _ = created_slot.borrow_mut().take();
    Ok(Some(ActivePortalShortcutSession { session, path }))
}

fn dispatch_portal_shortcut_event(
    active: Option<&ActivePortalShortcutSession>,
    session_path: &str,
    shortcut_id: &str,
    state: HotKeyState,
    handler: &ShortcutEventHandler,
) {
    if let Some(id) = portal_shortcut_event_id(
        active.map(|active| active.path.as_str()),
        session_path,
        shortcut_id,
    ) {
        handler(GlobalHotKeyEvent { id, state });
    }
}

/// 仅当 Portal 会话中已生效（trigger 非空）的快捷键集合与当前请求集合精确一致时才跳过 `BindShortcuts`。
/// 若存在已禁用但仍挂着非空 trigger 的残留绑定，必须重新绑定以释放 KWin 的全局抢占；
/// 若残留条目 trigger 已为空则忽略，避免反复弹出授权窗。
fn portal_shortcuts_already_bound(existing: &[(&str, &str)], requested: &[HotKey]) -> bool {
    if requested.is_empty() {
        return false;
    }
    let requested_ids = requested
        .iter()
        .map(|hotkey| hotkey.id().to_string())
        .collect::<Vec<_>>();
    let all_requested_bound = requested_ids.iter().all(|expected_id| {
        existing
            .iter()
            .any(|(id, trigger)| *id == expected_id && !trigger.trim().is_empty())
    });
    let no_stale_active_binding = existing.iter().all(|(id, trigger)| {
        trigger.trim().is_empty() || requested_ids.iter().any(|expected| expected == id)
    });
    all_requested_bound && no_stale_active_binding
}

fn portal_shortcut_event_id(
    active_session_path: Option<&str>,
    event_session_path: &str,
    shortcut_id: &str,
) -> Option<u32> {
    (active_session_path == Some(event_session_path))
        .then(|| shortcut_id.parse().ok())
        .flatten()
}

/// 将 keyboard-types 按键转换为 XDG GlobalShortcuts preferred_trigger。
/// 映射与 wayclip-global-hotkey 0.7.0 的 Wayland 后端保持兼容。
fn hotkey_to_wayland_trigger(hotkey: HotKey) -> Option<String> {
    let mut modifiers = String::new();
    if hotkey.mods.contains(Modifiers::CONTROL) {
        modifiers.push_str("CTRL+");
    }
    if hotkey.mods.contains(Modifiers::SHIFT) {
        modifiers.push_str("SHIFT+");
    }
    if hotkey.mods.contains(Modifiers::ALT) {
        modifiers.push_str("ALT+");
    }
    if hotkey.mods.intersects(Modifiers::SUPER | Modifiers::META) {
        modifiers.push_str("LOGO+");
    }

    let key = match hotkey.key {
        Code::KeyA => "a",
        Code::KeyB => "b",
        Code::KeyC => "c",
        Code::KeyD => "d",
        Code::KeyE => "e",
        Code::KeyF => "f",
        Code::KeyG => "g",
        Code::KeyH => "h",
        Code::KeyI => "i",
        Code::KeyJ => "j",
        Code::KeyK => "k",
        Code::KeyL => "l",
        Code::KeyM => "m",
        Code::KeyN => "n",
        Code::KeyO => "o",
        Code::KeyP => "p",
        Code::KeyQ => "q",
        Code::KeyR => "r",
        Code::KeyS => "s",
        Code::KeyT => "t",
        Code::KeyU => "u",
        Code::KeyV => "v",
        Code::KeyW => "w",
        Code::KeyX => "x",
        Code::KeyY => "y",
        Code::KeyZ => "z",
        Code::Backslash => "backslash",
        Code::BracketLeft => "bracketleft",
        Code::BracketRight => "bracketright",
        Code::Backquote => "grave",
        Code::Comma => "comma",
        Code::Digit0 => "0",
        Code::Digit1 => "1",
        Code::Digit2 => "2",
        Code::Digit3 => "3",
        Code::Digit4 => "4",
        Code::Digit5 => "5",
        Code::Digit6 => "6",
        Code::Digit7 => "7",
        Code::Digit8 => "8",
        Code::Digit9 => "9",
        Code::Equal => "equal",
        Code::Minus => "minus",
        Code::Period => "period",
        Code::Quote => "apostrophe",
        Code::Semicolon => "semicolon",
        Code::Slash => "slash",
        Code::Backspace => "BackSpace",
        Code::CapsLock => "Caps_Lock",
        Code::Enter => "Return",
        Code::Space => "space",
        Code::Tab => "Tab",
        Code::Delete => "Delete",
        Code::End => "End",
        Code::Home => "Home",
        Code::Insert => "Insert",
        Code::PageDown => "Page_Down",
        Code::PageUp => "Page_Up",
        Code::ArrowDown => "Down",
        Code::ArrowLeft => "Left",
        Code::ArrowRight => "Right",
        Code::ArrowUp => "Up",
        Code::Numpad0 => "KP_0",
        Code::Numpad1 => "KP_1",
        Code::Numpad2 => "KP_2",
        Code::Numpad3 => "KP_3",
        Code::Numpad4 => "KP_4",
        Code::Numpad5 => "KP_5",
        Code::Numpad6 => "KP_6",
        Code::Numpad7 => "KP_7",
        Code::Numpad8 => "KP_8",
        Code::Numpad9 => "KP_9",
        Code::NumpadAdd => "KP_Add",
        Code::NumpadDecimal => "KP_Decimal",
        Code::NumpadDivide => "KP_Divide",
        Code::NumpadMultiply => "KP_Multiply",
        Code::NumpadSubtract => "KP_Subtract",
        Code::Escape => "Escape",
        Code::PrintScreen => "Print",
        Code::ScrollLock => "Scroll_Lock",
        Code::NumLock => "Num_Lock",
        Code::F1 => "F1",
        Code::F2 => "F2",
        Code::F3 => "F3",
        Code::F4 => "F4",
        Code::F5 => "F5",
        Code::F6 => "F6",
        Code::F7 => "F7",
        Code::F8 => "F8",
        Code::F9 => "F9",
        Code::F10 => "F10",
        Code::F11 => "F11",
        Code::F12 => "F12",
        Code::AudioVolumeDown => "XF86AudioLowerVolume",
        Code::AudioVolumeMute => "XF86AudioMute",
        Code::AudioVolumeUp => "XF86AudioRaiseVolume",
        Code::MediaPlay => "XF86AudioPlay",
        Code::MediaPause => "XF86AudioPause",
        Code::MediaStop => "XF86AudioStop",
        Code::MediaTrackNext => "XF86AudioNext",
        Code::MediaTrackPrevious => "XF86AudioPrev",
        Code::Pause => "Pause",
        _ => return None,
    };
    modifiers.push_str(key);
    Some(modifiers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_default_shortcuts_for_the_wayland_portal() {
        assert_eq!(
            hotkey_to_wayland_trigger("Ctrl+Alt+Space".parse().unwrap()).as_deref(),
            Some("CTRL+ALT+space")
        );
        assert_eq!(
            hotkey_to_wayland_trigger("Ctrl+Alt+KeyI".parse().unwrap()).as_deref(),
            Some("CTRL+ALT+i")
        );
    }

    #[test]
    fn only_dispatches_events_from_the_active_portal_session() {
        assert_eq!(
            portal_shortcut_event_id(Some("/session/current"), "/session/current", "42"),
            Some(42)
        );
        assert_eq!(
            portal_shortcut_event_id(Some("/session/current"), "/session/old", "42"),
            None
        );
        assert_eq!(
            portal_shortcut_event_id(Some("/session/current"), "/session/current", "invalid"),
            None
        );
    }

    #[test]
    fn skips_rebind_when_portal_already_has_all_requested_shortcuts() {
        let launcher: HotKey = "Ctrl+Alt+Space".parse().unwrap();
        let quick_input: HotKey = "Ctrl+Alt+KeyI".parse().unwrap();
        let launcher_id = launcher.id().to_string();
        let quick_input_id = quick_input.id().to_string();

        assert!(portal_shortcuts_already_bound(
            &[
                (launcher_id.as_str(), "Ctrl+Alt+Space"),
                (quick_input_id.as_str(), "Ctrl+Alt+I"),
            ],
            &[launcher, quick_input],
        ));
        assert!(!portal_shortcuts_already_bound(
            &[(launcher_id.as_str(), "Ctrl+Alt+Space")],
            &[launcher, quick_input],
        ));
        assert!(!portal_shortcuts_already_bound(
            &[
                (launcher_id.as_str(), "Ctrl+Alt+Space"),
                (quick_input_id.as_str(), ""),
            ],
            &[launcher, quick_input],
        ));
        // 关闭单个快捷键后，若 KWin 仍保留被禁快捷键的有效绑定，必须重新绑定以释放全局吞键。
        assert!(!portal_shortcuts_already_bound(
            &[
                (launcher_id.as_str(), "Ctrl+Alt+Space"),
                (quick_input_id.as_str(), "Ctrl+Alt+I"),
            ],
            &[launcher],
        ));
        // 若多余历史条目的 trigger 已为空，不误触发重复授权弹窗。
        assert!(portal_shortcuts_already_bound(
            &[
                (launcher_id.as_str(), "Ctrl+Alt+Space"),
                (quick_input_id.as_str(), ""),
            ],
            &[launcher],
        ));
    }
}
