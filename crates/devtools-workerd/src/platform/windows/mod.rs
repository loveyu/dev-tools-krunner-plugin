mod quick_input;

pub use quick_input::QuickInputWindow;

use std::borrow::Cow;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr::null_mut;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use devtools_core::LanguageMode;
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager};
use tao::event_loop::{EventLoopBuilder, EventLoopProxy};
use tao::platform::windows::WindowExtWindows;
use tao::window::Window;
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, POINT,
};
use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
use windows_sys::Win32::Graphics::Gdi::{GetDC, GetPixel, ReleaseDC};
use windows_sys::Win32::System::Threading::{
    CreateEventW, OpenEventW, SetEvent, WaitForMultipleObjects,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE, VK_LBUTTON};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, GetCursorPos, IsIconic, SetForegroundWindow,
    ShowWindow, ASFW_ANY, SW_RESTORE, SW_SHOW,
};
use wry::{WebView, WebViewBuilder};

use crate::registry::ToolRegistry;
use crate::ColorPickResult;
use crate::UserEvent;

pub fn configure_webview<'a>(
    builder: WebViewBuilder<'a>,
    html: &'static str,
    development_url: Option<&str>,
) -> WebViewBuilder<'a> {
    if let Some(url) = development_url {
        return builder.with_url(url);
    }
    builder
        .with_custom_protocol("devtools".to_owned(), move |_id, request| {
            let path = request.uri().path();
            if path == "/" || path == "/index.html" {
                wry::http::Response::builder()
                    .header("Content-Type", "text/html; charset=utf-8")
                    .body(Cow::Borrowed(html.as_bytes()))
                    .expect("static WebView response should be valid")
            } else {
                wry::http::Response::builder()
                    .status(404)
                    .body(Cow::Borrowed(&b"Not Found"[..]))
                    .expect("static 404 response should be valid")
            }
        })
        .with_url("devtools://localhost/index.html")
}

pub fn build_webview(
    builder: WebViewBuilder<'_>,
    window: &Window,
) -> Result<WebView, Box<dyn std::error::Error>> {
    Ok(builder.build(window)?)
}

pub fn configure_event_loop(_builder: &mut EventLoopBuilder<UserEvent>) {}

/// Windows WebView2 自定义协议映射为无端口 `http://devtools.localhost/...`。
pub fn allow_windows_custom_protocol_host() -> bool {
    true
}

pub fn hide_window(window: &Window) {
    window.set_visible(false);
}

/// 将主工作台窗口可靠还原、置于最前并聚焦 WebView（含最小化场景，绕过 tao set_focus 对最小化窗口的跳过逻辑）。
pub fn present_window(window: &Window, webview: &WebView) {
    if window.is_minimized() {
        window.set_minimized(false);
    }
    window.set_visible(true);
    let hwnd = window.hwnd() as HWND;
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        } else {
            ShowWindow(hwnd, SW_SHOW);
        }
        BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
    }
    if let Err(error) = webview.focus() {
        eprintln!("devtools-workerd: failed to focus webview: {error}");
    }
}

pub fn copy_text(text: &str) -> Result<(), String> {
    // Windows 全局剪贴板偶发被剪贴板工具或 RDP 短暂占用；做有限短退避重试减少静默失败。
    let mut last_error = String::new();
    for attempt in 0..3 {
        match arboard::Clipboard::new().and_then(|mut clipboard| clipboard.set_text(text)) {
            Ok(()) => return Ok(()),
            Err(error) => {
                last_error = error.to_string();
                if attempt < 2 {
                    thread::sleep(Duration::from_millis(25));
                }
            }
        }
    }
    Err(last_error)
}

/// 用系统默认应用打开外部链接：http(s) 交给默认浏览器，mailto 交给默认邮件客户端。
/// WebView 以自定义协议加载，无法自行打开新窗口，必须交给 Shell 打开。
pub fn open_external_url(url: &str) -> Result<(), String> {
    let parsed = url::Url::parse(url).map_err(|error| format!("invalid url: {error}"))?;
    if !matches!(parsed.scheme(), "http" | "https" | "mailto") {
        return Err(format!("refused to open external url: {url}"));
    }
    Command::new("explorer")
        .arg(parsed.as_str())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(reap_in_background)
        .map_err(|error| format!("failed to open url with explorer: {error}"))
}

/// 后台等待子进程退出并回收：worker 是长驻进程，spawn 后不管会随使用累积僵尸。
fn reap_in_background(mut child: std::process::Child) {
    thread::spawn(move || {
        let _ = child.wait();
    });
}

/// Windows 下隐藏外部 CLI 子进程的控制台闪烁窗口。
pub fn configure_isolated_command(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

/// 终止外部子进程并回收退出状态。
pub fn terminate_child_process(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Windows 下 ExifTool 默认按系统 ANSI 代码页解析参数，需显式开启 UTF-8 文件名支持。
pub fn exiftool_extra_args() -> &'static [&'static str] {
    &["-charset", "filename=UTF8"]
}

pub fn pick_metadata_path() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Choose an image, video, or media file")
        .pick_file()
}

/// Windows 使用桌面 DC 读取全局光标像素，可自然跨越所有已连接显示器。
pub fn start_screen_color_picker(request_id: String, proxy: EventLoopProxy<UserEvent>) {
    thread::spawn(move || {
        let result = pick_windows_color(&request_id);
        let _ = proxy.send_event(UserEvent::ColorPickingFinished(result));
    });
}

/// 取色等待的总上限：用户切走或遗忘时按取消收场并回收线程，
/// 否则 10ms 轮询线程会永久自旋，多次触发后不断累积。
const PICK_TOTAL_TIMEOUT: Duration = Duration::from_secs(60);

fn pick_windows_color(request_id: &str) -> ColorPickResult {
    let deadline = Instant::now() + PICK_TOTAL_TIMEOUT;
    while unsafe { GetAsyncKeyState(VK_LBUTTON as i32) } < 0 {
        if Instant::now() >= deadline {
            return ColorPickResult::cancelled(request_id.to_owned());
        }
        thread::sleep(Duration::from_millis(10));
    }
    loop {
        if Instant::now() >= deadline {
            return ColorPickResult::cancelled(request_id.to_owned());
        }
        if unsafe { GetAsyncKeyState(VK_ESCAPE as i32) } < 0 {
            return ColorPickResult::cancelled(request_id.to_owned());
        }
        if unsafe { GetAsyncKeyState(VK_LBUTTON as i32) } < 0 {
            let mut point = POINT::default();
            if unsafe { GetCursorPos(&mut point) } == 0 {
                return ColorPickResult::error(request_id.to_owned(), "GetCursorPos failed");
            }
            let desktop = unsafe { GetDC(null_mut()) };
            if desktop.is_null() {
                return ColorPickResult::error(request_id.to_owned(), "GetDC failed");
            }
            let color = unsafe { GetPixel(desktop, point.x, point.y) };
            unsafe { ReleaseDC(null_mut(), desktop) };
            if color == u32::MAX {
                return ColorPickResult::error(request_id.to_owned(), "GetPixel failed");
            }
            return ColorPickResult::success(
                request_id.to_owned(),
                (color & 0xff) as u8,
                ((color >> 8) & 0xff) as u8,
                ((color >> 16) & 0xff) as u8,
            );
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// 返回当前系统可用的输入法列表；Windows 暂不自动切换 IME，返回空列表。
pub fn available_input_methods() -> Vec<devtools_core::InputMethodOption> {
    Vec::new()
}

pub fn ensure_display_available() -> Result<(), &'static str> {
    Ok(())
}

/// Windows 全局快捷键后端；注册操作仍由 Win32 消息循环所在主线程发起。
pub struct GlobalShortcutBackend {
    manager: GlobalHotKeyManager,
    registered: Vec<HotKey>,
}

impl GlobalShortcutBackend {
    pub fn new(
        handler: impl Fn(GlobalHotKeyEvent) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        GlobalHotKeyEvent::set_event_handler(Some(handler));
        Ok(Self {
            manager: GlobalHotKeyManager::new().map_err(|error| error.to_string())?,
            registered: Vec::new(),
        })
    }

    pub fn is_async(&self) -> bool {
        false
    }

    pub fn replace_async(
        &mut self,
        next: Vec<HotKey>,
        on_done: Box<dyn FnOnce(Result<(), String>) + Send>,
    ) -> Result<(), String> {
        let result = self.replace(&next);
        on_done(result);
        Ok(())
    }

    pub fn replace(&mut self, next: &[HotKey]) -> Result<(), String> {
        if next == self.registered {
            return Ok(());
        }
        let previous = self.registered.clone();
        if !previous.is_empty() {
            self.manager
                .unregister_all(&previous)
                .map_err(|error| error.to_string())?;
        }
        if !next.is_empty() {
            if let Err(error) = self.manager.register_all(next) {
                if !previous.is_empty() {
                    let _ = self.manager.register_all(&previous);
                }
                return Err(error.to_string());
            }
        }
        self.registered = next.to_vec();
        Ok(())
    }
}

pub fn restart(executable: &Path) {
    match Command::new(executable).spawn() {
        Ok(_) => std::process::exit(0),
        Err(error) => eprintln!("devtools-workerd: failed to restart: {error}"),
    }
}

pub fn config_root_from_environment() -> io::Result<PathBuf> {
    std::env::var_os("APPDATA")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "APPDATA is not set"))
}

pub fn data_root_from_environment() -> io::Result<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "LOCALAPPDATA is not set"))
}

pub fn autostart_path(config_root: &Path) -> PathBuf {
    config_root
        .join("Microsoft/Windows/Start Menu/Programs/Startup")
        .join("DevTools Worker.cmd")
}

pub fn autostart_entry(executable: &Path) -> String {
    let executable = executable.to_string_lossy().replace('%', "%%");
    format!("@chcp 65001 >nul\r\n@start \"\" \"{executable}\"\r\n")
}

pub struct TrayManager {
    tray: Option<TrayIcon>,
    settings: MenuItem,
    restart: MenuItem,
    quit: MenuItem,
    menu: Menu,
}

impl TrayManager {
    pub fn new(proxy: EventLoopProxy<UserEvent>) -> Self {
        let settings = MenuItem::with_id("settings", "Settings", true, None);
        let restart = MenuItem::with_id("restart", "Restart", true, None);
        let quit = MenuItem::with_id("quit", "Quit", true, None);
        let menu = Menu::with_items(&[&settings, &restart, &quit])
            .expect("static tray menu should be valid");

        let click_proxy = proxy.clone();
        TrayIconEvent::set_event_handler(Some(move |event| {
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            ) {
                let _ = click_proxy.send_event(UserEvent::OpenLauncher);
            }
        }));

        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            let action = match event.id.0.as_str() {
                "settings" => Some(UserEvent::OpenSettings),
                "restart" => Some(UserEvent::Restart),
                "quit" => Some(UserEvent::Quit),
                _ => None,
            };
            if let Some(action) = action {
                let _ = proxy.send_event(action);
            }
        }));

        Self {
            tray: None,
            settings,
            restart,
            quit,
            menu,
        }
    }

    pub fn set_visible(&mut self, visible: bool, language: LanguageMode) -> Result<(), String> {
        self.update_labels(language);
        if visible && self.tray.is_none() {
            self.tray = Some(
                TrayIconBuilder::new()
                    .with_tooltip("DevTools")
                    .with_icon(create_icon()?)
                    .with_menu(Box::new(self.menu.clone()))
                    .with_menu_on_left_click(false)
                    .build()
                    .map_err(|error| error.to_string())?,
            );
        } else if !visible {
            self.shutdown();
        }
        Ok(())
    }

    pub fn shutdown(&mut self) {
        self.tray = None;
    }

    fn update_labels(&self, language: LanguageMode) {
        let labels = match resolve_language(language) {
            LanguageMode::SimplifiedChinese => ("设置", "重启", "退出"),
            LanguageMode::TraditionalChinese => ("設定", "重新啟動", "結束"),
            LanguageMode::System | LanguageMode::English => ("Settings", "Restart", "Quit"),
        };
        self.settings.set_text(labels.0);
        self.restart.set_text(labels.1);
        self.quit.set_text(labels.2);
    }
}

fn resolve_language(language: LanguageMode) -> LanguageMode {
    if language != LanguageMode::System {
        return language;
    }
    system_language()
}

/// 返回当前 Windows 用户对应的受支持界面语言。
pub fn system_language() -> LanguageMode {
    let mut buffer = [0u16; 85];
    let length = unsafe { GetUserDefaultLocaleName(buffer.as_mut_ptr(), buffer.len() as i32) };
    if length <= 1 {
        return LanguageMode::English;
    }
    let locale = String::from_utf16_lossy(&buffer[..length as usize - 1]);
    LanguageMode::from_locale(&locale)
}

fn create_icon() -> Result<Icon, String> {
    Icon::from_rgba(
        crate::app_icon::rgba(),
        crate::app_icon::ICON_SIZE,
        crate::app_icon::ICON_SIZE,
    )
    .map_err(|error| error.to_string())
}

/// Windows 没有 session D-Bus，单实例转发用命名事件实现：
/// 已就绪的 Worker 在 `Local\DevTools.Open<Method>` 上等待，第二个进程
/// `OpenEventW + SetEvent` 后直接退出，事件由这里的后台线程转投主循环。
const WORKER_EVENT_PREFIX: &str = "Local\\DevTools.Open";
/// `OpenEventW` 所需的最小访问权（EVENT_MODIFY_STATE，仅用于 SetEvent）。
const EVENT_MODIFY_STATE_ACCESS: u32 = 0x0002;
const WAIT_OBJECT_0: u32 = 0;
const WAIT_INFINITE: u32 = u32::MAX;
/// 与 Linux 侧 WorkerService 支持转发的方法一一对应。
const WORKER_FORWARD_METHODS: [&str; 3] = ["OpenSettings", "OpenLauncher", "OpenQuickInput"];

fn worker_event_name(method: &str) -> Vec<u16> {
    format!("{WORKER_EVENT_PREFIX}{method}")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect()
}

/// HANDLE 是裸指针、默认不跨线程；命名事件句柄只用于等待/置位/关闭，
/// 由单一后台线程持有，包一层声明 Send 以便移入等待线程。
struct SendHandle(HANDLE);

unsafe impl Send for SendHandle {}

pub struct IpcGuard {
    shutdown: HANDLE,
    worker: Option<JoinHandle<()>>,
}

impl Drop for IpcGuard {
    fn drop(&mut self) {
        unsafe { SetEvent(self.shutdown) };
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        unsafe { CloseHandle(self.shutdown) };
    }
}

pub fn start_ipc(
    proxy: EventLoopProxy<UserEvent>,
    registry: Arc<ToolRegistry>,
    _webview_ready: Arc<AtomicBool>,
) -> Result<IpcGuard, Box<dyn std::error::Error>> {
    let _tool_router = (registry, crate::ipc::tool_event);

    let mut handles: Vec<HANDLE> = Vec::new();
    for (index, method) in WORKER_FORWARD_METHODS.iter().enumerate() {
        let name = worker_event_name(method);
        let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, name.as_ptr()) };
        if handle.is_null() {
            for created in &handles {
                unsafe { CloseHandle(*created) };
            }
            return Err(format!(
                "failed to create worker named event for {method}: {}",
                unsafe { GetLastError() }
            )
            .into());
        }
        // 首个命名事件已存在说明已有常驻 Worker 实例在运行，禁止双实例并存争抢事件与配置。
        if index == 0 && unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            unsafe { CloseHandle(handle) };
            return Err("another devtools-workerd instance is already running".into());
        }
        handles.push(handle);
    }
    let shutdown = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    if shutdown.is_null() {
        for handle in &handles {
            unsafe { CloseHandle(*handle) };
        }
        return Err("failed to create worker shutdown event".into());
    }
    let owned_handles: Vec<SendHandle> = handles.into_iter().map(SendHandle).collect();
    let shutdown_handle = SendHandle(shutdown);
    let worker = thread::spawn(move || {
        // 显式按整体捕获 SendHandle，避免 Rust 2021 拆分捕获裸指针字段导致 !Send。
        let shutdown_handle = shutdown_handle;
        let mut raw: Vec<HANDLE> = owned_handles.iter().map(|handle| handle.0).collect();
        raw.push(shutdown_handle.0);
        let total = raw.len() as u32;
        loop {
            let index = unsafe { WaitForMultipleObjects(total, raw.as_ptr(), 0, WAIT_INFINITE) };
            if !(WAIT_OBJECT_0..WAIT_OBJECT_0 + total).contains(&index) {
                break;
            }
            let slot = (index - WAIT_OBJECT_0) as usize;
            if slot == owned_handles.len() {
                break;
            }
            let event = match slot {
                0 => UserEvent::OpenSettings,
                1 => UserEvent::OpenLauncher,
                _ => UserEvent::OpenQuickInput,
            };
            if proxy.send_event(event).is_err() {
                break;
            }
        }
        for handle in owned_handles {
            unsafe { CloseHandle(handle.0) };
        }
    });
    Ok(IpcGuard {
        shutdown,
        worker: Some(worker),
    })
}

pub fn request_existing_worker(method: &str) -> bool {
    if !WORKER_FORWARD_METHODS.contains(&method) {
        return false;
    }
    let name = worker_event_name(method);
    // 打开失败说明没有已就绪的旧实例（或其服务尚未创建），由调用方正常启动。
    let handle = unsafe { OpenEventW(EVENT_MODIFY_STATE_ACCESS, 0, name.as_ptr()) };
    if handle.is_null() {
        return false;
    }
    // 允许已运行的后台 Worker 在收到信号后将快速输入/主窗口置前并获取焦点。
    unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    let signaled = unsafe { SetEvent(handle) } != 0;
    unsafe { CloseHandle(handle) };
    signaled
}
