use global_hotkey::hotkey::HotKey;
use global_hotkey::HotKeyState;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use tao::event_loop::EventLoopProxy;

use crate::{platform, UserEvent};
use devtools_core::Settings;

const NO_HOTKEY: u32 = u32::MAX;

/// 跨平台全局快捷键管理器。
///
/// - Linux Wayland：通过 `PortalShortcutBackend` 异步派发到其专用 Tokio 线程，
///   避免 KDE 首次绑定授权弹窗（最长 60s）阻塞主事件循环。
/// - Windows / Linux X11：保留 `GlobalHotKeyManager` 在事件循环主线程同步调用，
///   严格遵守 Win32/X11 线程亲和性，不使用 `unsafe impl Send`。
pub struct ShortcutManager {
    backend: platform::GlobalShortcutBackend,
    /// `None` 表示异步绑定在途或上次操作失败，此时不允许用空集合短路，
    /// 防止“修改失败后关闭快捷键”命中 `[] == []` 残留幽灵快捷键。
    registered: Option<Vec<HotKey>>,
    launcher_id: Arc<AtomicU32>,
    quick_input_id: Arc<AtomicU32>,
}

impl ShortcutManager {
    /// 提前设置 global_hotkey 库依赖的环境变量。
    /// 必须在 Application 启动任何后台线程之前调用：多线程进程内调用
    /// `std::env::set_var` 与并发 getenv 构成未定义行为（Rust 2024 起为 unsafe）。
    pub fn prepare_environment() {
        std::env::set_var("GLOBAL_HOTKEY_APP_ID", "org.loveyu.DevTools");
    }

    pub fn new(proxy: EventLoopProxy<UserEvent>) -> Result<Self, String> {
        let launcher_id = Arc::new(AtomicU32::new(NO_HOTKEY));
        let quick_input_id = Arc::new(AtomicU32::new(NO_HOTKEY));
        let event_launcher_id = Arc::clone(&launcher_id);
        let event_quick_input_id = Arc::clone(&quick_input_id);
        let backend = platform::GlobalShortcutBackend::new(move |event| {
            if event.state() == HotKeyState::Pressed {
                if event.id() == event_launcher_id.load(Ordering::Acquire) {
                    let _ = proxy.send_event(UserEvent::OpenLauncher);
                } else if event.id() == event_quick_input_id.load(Ordering::Acquire) {
                    let _ = proxy.send_event(UserEvent::OpenQuickInput);
                }
            }
        })?;
        Ok(Self {
            backend,
            registered: Some(Vec::new()),
            launcher_id,
            quick_input_id,
        })
    }

    /// 校验设置中的快捷键定义；不触碰注册后端，可在事件循环线程同步调用。
    pub fn validate(&self, settings: &Settings) -> Result<(), String> {
        validate_hotkeys(settings).map(|_| ())
    }

    /// 重启或退出前主动注销当前所有全局快捷键，避免 Windows 重启竞态导致新进程抢占失败。
    pub fn unregister_all(&mut self) {
        self.registered = None;
        self.launcher_id.store(NO_HOTKEY, Ordering::Release);
        self.quick_input_id.store(NO_HOTKEY, Ordering::Release);
        let _ = self.backend.replace(&[]);
    }

    /// 发起一次快捷键更新；结果统一经 `on_done` 回调返回。
    pub fn apply_async(
        &mut self,
        settings: Settings,
        on_done: impl FnOnce(Result<(), String>) + Send + 'static,
    ) -> Result<(), String> {
        let (launcher, quick_input) = validate_hotkeys(&settings)?;
        let next = [launcher, quick_input]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        if should_short_circuit_registered(self.registered.as_deref(), &next) {
            on_done(Ok(()));
            return Ok(());
        }

        if self.backend.is_async() {
            // 置为未知态，防止在途/失败期间被后续空集合错误短路；
            // 原子 ID 与最终已注册集合均由主循环在确认最新代次后经 `record_outcome` 统一提交。
            self.registered = None;
            self.backend.replace_async(next, Box::new(on_done))
        } else {
            let result = self.backend.replace(&next);
            match &result {
                Ok(()) => {
                    self.launcher_id.store(
                        launcher.map_or(NO_HOTKEY, |value| value.id()),
                        Ordering::Release,
                    );
                    self.quick_input_id.store(
                        quick_input.map_or(NO_HOTKEY, |value| value.id()),
                        Ordering::Release,
                    );
                    self.registered = Some(next);
                }
                Err(_) => {
                    self.registered = None;
                }
            }
            on_done(result);
            Ok(())
        }
    }

    /// 在主事件循环中同步最新已确认的快捷键状态与事件分发 ID；
    /// 失败时将缓存置为 `None`，确保下次关闭或重绑强制调用底层后端。
    pub fn record_outcome(&mut self, settings: &Settings, succeeded: bool) {
        if !succeeded {
            self.registered = None;
            return;
        }
        if let Ok((launcher, quick_input)) = validate_hotkeys(settings) {
            self.launcher_id.store(
                launcher.map_or(NO_HOTKEY, |value| value.id()),
                Ordering::Release,
            );
            self.quick_input_id.store(
                quick_input.map_or(NO_HOTKEY, |value| value.id()),
                Ordering::Release,
            );
            self.registered = Some([launcher, quick_input].into_iter().flatten().collect());
        }
    }
}

fn should_short_circuit_registered(registered: Option<&[HotKey]>, next: &[HotKey]) -> bool {
    registered == Some(next)
}

/// 校验快捷键定义并返回解析结果；与注册解耦以便事件循环线程提前反馈输入错误。
fn validate_hotkeys(settings: &Settings) -> Result<(Option<HotKey>, Option<HotKey>), String> {
    let launcher = settings
        .global_shortcut_enabled
        .then(|| parse_shortcut(&settings.global_shortcut))
        .transpose()?;
    let quick_input = settings
        .quick_input_enabled
        .then(|| parse_shortcut(&settings.quick_input_shortcut))
        .transpose()?;
    if launcher.is_some() && launcher == quick_input {
        return Err("launcher and quick input shortcuts must be different".to_owned());
    }
    Ok((launcher, quick_input))
}

fn parse_shortcut(value: &str) -> Result<HotKey, String> {
    let hotkey = value
        .trim()
        .parse::<HotKey>()
        .map_err(|error| error.to_string())?;
    if hotkey.mods.is_empty() {
        return Err("global shortcut must contain at least one modifier".to_owned());
    }
    Ok(hotkey)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_portable_shortcut_syntax() {
        assert!(parse_shortcut("Ctrl+Alt+Space").is_ok());
        assert!(parse_shortcut("Shift+KeyQ").is_ok());
    }

    #[test]
    fn rejects_empty_invalid_and_unmodified_shortcuts() {
        assert!(parse_shortcut("").is_err());
        assert!(parse_shortcut("Ctrl+not-a-key").is_err());
        assert_eq!(
            parse_shortcut("Space").expect_err("无修饰键必须拒绝"),
            "global shortcut must contain at least one modifier"
        );
    }

    fn settings_with(launcher: &str, quick_input: &str) -> Settings {
        Settings {
            global_shortcut_enabled: true,
            global_shortcut: launcher.to_owned(),
            quick_input_enabled: true,
            quick_input_shortcut: quick_input.to_owned(),
            ..Settings::default()
        }
    }

    #[test]
    fn validates_distinct_shortcuts() {
        assert!(validate_hotkeys(&settings_with("Ctrl+Alt+Space", "Ctrl+Alt+KeyI")).is_ok());
        assert!(validate_hotkeys(&settings_with("Ctrl+Alt+Space", "Ctrl+Alt+Space")).is_err());
        assert!(validate_hotkeys(&settings_with("not-a-key", "Ctrl+Alt+KeyI")).is_err());
        assert!(validate_hotkeys(&settings_with("Space", "Ctrl+Alt+KeyI")).is_err());
    }

    #[test]
    fn unknown_registered_state_never_short_circuits_empty_disable() {
        let hotkey = parse_shortcut("Ctrl+Alt+Space").expect("合法快捷键");
        assert!(should_short_circuit_registered(Some(&[]), &[]));
        assert!(should_short_circuit_registered(Some(&[hotkey]), &[hotkey]));
        // 失败或异步在途导致缓存置为 None 后，关闭快捷键（[]）不得短路。
        assert!(!should_short_circuit_registered(None, &[]));
        assert!(!should_short_circuit_registered(None, &[hotkey]));
    }
}
