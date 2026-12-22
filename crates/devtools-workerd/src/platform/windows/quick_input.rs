use std::cell::RefCell;
use std::mem::{size_of, transmute};
use std::ptr::{null, null_mut};

use devtools_core::Settings;
use tao::event_loop::EventLoopProxy;
use windows_sys::Win32::Foundation::{GetLastError, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontW, DeleteObject, GetDC, GetMonitorInfoW, GetTextMetricsW, MonitorFromPoint,
    ReleaseDC, SelectObject, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, COLOR_WINDOW, DEFAULT_CHARSET,
    DEFAULT_PITCH, FF_DONTCARE, FW_NORMAL, HBRUSH, HFONT, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, OUT_DEFAULT_PRECIS, TEXTMETRICW,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SetFocus, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_MENU, VK_RETURN, VK_SHIFT, VK_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, CallWindowProcW, CreateWindowExW, DefWindowProcW, DestroyWindow,
    GetCursorPos, GetParent, GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW, IsIconic,
    IsWindowVisible, LoadCursorW, MoveWindow, RegisterClassW, SendMessageW, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, CS_HREDRAW, CS_VREDRAW,
    ES_AUTOVSCROLL, ES_MULTILINE, ES_WANTRETURN, GWLP_USERDATA, GWLP_WNDPROC, HWND_TOPMOST,
    IDC_ARROW, SWP_NOACTIVATE, SW_HIDE, SW_RESTORE, SW_SHOW, WM_CHAR, WM_CLOSE, WM_COMMAND,
    WM_KEYDOWN, WM_NCDESTROY, WM_SETFONT, WM_SIZE, WNDCLASSW, WNDPROC, WS_BORDER, WS_CHILD,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE, WS_VSCROLL,
};

use super::copy_text;
use crate::quick_input::MAX_LOADED_HISTORY;
use crate::UserEvent;

const CLASS_NAME: &[u16] = &[
    b'D' as u16,
    b'e' as u16,
    b'v' as u16,
    b'T' as u16,
    b'o' as u16,
    b'o' as u16,
    b'l' as u16,
    b's' as u16,
    b'Q' as u16,
    b'u' as u16,
    b'i' as u16,
    b'c' as u16,
    b'k' as u16,
    0,
];
const EM_GETLINECOUNT: u32 = 0x00BA;
const EM_LINEFROMCHAR: u32 = 0x00C9;
const EM_GETSEL: u32 = 0x00B0;
const EM_SETSEL: u32 = 0x00B1;
const EM_REPLACESEL: u32 = 0x00C2;
const EN_CHANGE: u16 = 0x0300;
const DEFAULT_DPI: i32 = 96;
const QUICK_INPUT_MAX_AUTO_HEIGHT: i32 = 420;

struct MutableQuickState {
    history: Vec<String>,
    history_cursor: usize,
    width: i32,
    min_height: i32,
    max_height: i32,
    current_height: i32,
    margin: i32,
    line_height: i32,
    dpi: i32,
    font: HFONT,
}

/// 窗口状态的所有不可变句柄只读存放，避免重入 WndProc 形成 `&mut` 别名 UB；
/// 可变字段放在 `RefCell` 内，每次借用在调用 Win32 API 之前释放。
struct WindowState {
    parent: HWND,
    edit: HWND,
    old_edit_proc: WNDPROC,
    proxy: EventLoopProxy<UserEvent>,
    mutable: RefCell<MutableQuickState>,
}

/// Windows 原生快速输入窗口使用多行 Win32 Edit，支持自动多行高度与清晰字体，不创建 WebView2。
pub struct QuickInputWindow {
    state: *mut WindowState,
}

impl QuickInputWindow {
    pub fn new(
        proxy: EventLoopProxy<UserEvent>,
        initial_history: Vec<String>,
    ) -> Result<Self, String> {
        unsafe {
            let instance = GetModuleHandleW(null());
            let class = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(parent_window_proc),
                hInstance: instance,
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                hbrBackground: (COLOR_WINDOW as usize + 1) as HBRUSH,
                lpszClassName: CLASS_NAME.as_ptr(),
                ..Default::default()
            };
            RegisterClassW(&class);
            let parent = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                CLASS_NAME.as_ptr(),
                CLASS_NAME.as_ptr(),
                WS_POPUP | WS_BORDER,
                0,
                0,
                560,
                56,
                null_mut(),
                null_mut(),
                instance,
                null(),
            );
            if parent.is_null() {
                return Err(format!("CreateWindowExW failed: {}", GetLastError()));
            }
            let edit_class = wide("EDIT");
            let edit = CreateWindowExW(
                0,
                edit_class.as_ptr(),
                null(),
                WS_CHILD
                    | WS_VISIBLE
                    | WS_BORDER
                    | WS_VSCROLL
                    | ES_MULTILINE as u32
                    | ES_AUTOVSCROLL as u32
                    | ES_WANTRETURN as u32,
                8,
                8,
                544,
                40,
                parent,
                null_mut(),
                instance,
                null(),
            );
            if edit.is_null() {
                DestroyWindow(parent);
                return Err(format!(
                    "creating quick input edit failed: {}",
                    GetLastError()
                ));
            }
            let dpi = cursor_monitor_dpi();
            let (font, line_height) = create_scaled_font(edit, dpi);
            if !font.is_null() {
                SendMessageW(edit, WM_SETFONT, font as WPARAM, 1);
            }
            let old_edit_proc = transmute::<isize, WNDPROC>(SetWindowLongPtrW(
                edit,
                GWLP_WNDPROC,
                edit_window_proc as *const () as isize,
            ));
            let state = Box::into_raw(Box::new(WindowState {
                parent,
                edit,
                old_edit_proc,
                proxy,
                mutable: RefCell::new(MutableQuickState {
                    history_cursor: initial_history.len(),
                    history: initial_history,
                    width: scale_for_dpi(560, dpi),
                    min_height: scale_for_dpi(56, dpi),
                    max_height: scale_for_dpi(QUICK_INPUT_MAX_AUTO_HEIGHT, dpi),
                    current_height: scale_for_dpi(56, dpi),
                    margin: scale_for_dpi(8, dpi),
                    line_height,
                    dpi,
                    font,
                }),
            }));
            SetWindowLongPtrW(parent, GWLP_USERDATA, state as isize);
            SetWindowLongPtrW(edit, GWLP_USERDATA, state as isize);
            Ok(Self { state })
        }
    }

    pub fn show(&self, settings: &Settings) {
        unsafe {
            let state = &*self.state;
            if IsWindowVisible(state.parent) != 0 {
                if IsIconic(state.parent) != 0 {
                    ShowWindow(state.parent, SW_RESTORE);
                }
                BringWindowToTop(state.parent);
                SetForegroundWindow(state.parent);
                SetFocus(state.edit);
                return;
            }
            // 按当前光标所在显示器的 Per-Monitor V2 有效 DPI 缩放字体、边距与窗口尺寸，
            // 避免多屏不同缩放比下拿到主屏或上一次隐藏位置的旧 DPI。
            let (x, y, width, min_height, max_height, margin, dpi) = bounded_geometry(settings);
            let previous_dpi = state.mutable.borrow().dpi;
            let mut old_font_to_delete: HFONT = null_mut();
            let mut new_font_to_apply: HFONT = null_mut();
            if dpi != previous_dpi {
                let (font, line_height) = create_scaled_font(state.edit, dpi);
                let mut guard = state.mutable.borrow_mut();
                old_font_to_delete = guard.font;
                guard.font = font;
                guard.dpi = dpi;
                guard.line_height = line_height;
                new_font_to_apply = font;
            }
            if !new_font_to_apply.is_null() {
                SendMessageW(state.edit, WM_SETFONT, new_font_to_apply as WPARAM, 1);
            }
            if !old_font_to_delete.is_null() {
                DeleteObject(old_font_to_delete as _);
            }
            {
                let mut guard = state.mutable.borrow_mut();
                guard.history_cursor = guard.history.len();
                guard.width = width;
                guard.min_height = min_height;
                guard.max_height = max_height;
                guard.current_height = min_height;
                guard.margin = margin;
            }
            SetWindowTextW(state.edit, wide("").as_ptr());
            SetWindowPos(
                state.parent,
                HWND_TOPMOST,
                x,
                y,
                width,
                min_height,
                SWP_NOACTIVATE,
            );
            MoveWindow(
                state.edit,
                margin,
                margin,
                (width - margin * 2).max(0),
                (min_height - margin * 2).max(0),
                1,
            );
            ShowWindow(state.parent, SW_SHOW);
            BringWindowToTop(state.parent);
            SetForegroundWindow(state.parent);
            SetFocus(state.edit);
        }
    }
}

impl Drop for QuickInputWindow {
    fn drop(&mut self) {
        unsafe {
            if !self.state.is_null() {
                let (parent, edit, old_edit_proc, font) = {
                    let state = &*self.state;
                    (
                        state.parent,
                        state.edit,
                        state.old_edit_proc,
                        state.mutable.borrow().font,
                    )
                };
                // 销毁窗口前先恢复原生 EDIT 过程，确保 DestroyWindow 正常派发 WM_DESTROY/WM_NCDESTROY 不泄漏控件资源。
                if let Some(proc_fn) = old_edit_proc {
                    SetWindowLongPtrW(edit, GWLP_WNDPROC, proc_fn as *const () as isize);
                }
                SetWindowLongPtrW(parent, GWLP_USERDATA, 0);
                SetWindowLongPtrW(edit, GWLP_USERDATA, 0);
                DestroyWindow(parent);
                if !font.is_null() {
                    DeleteObject(font as _);
                }
                drop(Box::from_raw(self.state));
                self.state = null_mut();
            }
        }
    }
}

unsafe fn monitor_dpi(monitor: HMONITOR) -> i32 {
    if monitor.is_null() {
        return DEFAULT_DPI;
    }
    let mut dpi_x: u32 = 0;
    let mut dpi_y: u32 = 0;
    if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) == 0 && dpi_y > 0 {
        dpi_y as i32
    } else {
        DEFAULT_DPI
    }
}

unsafe fn cursor_monitor_dpi() -> i32 {
    let mut cursor = POINT::default();
    if GetCursorPos(&mut cursor) == 0 {
        return DEFAULT_DPI;
    }
    monitor_dpi(MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST))
}

fn scale_for_dpi(logical: i32, dpi: i32) -> i32 {
    ((logical as i64 * dpi as i64 + (DEFAULT_DPI as i64 / 2)) / DEFAULT_DPI as i64) as i32
}

unsafe fn create_scaled_font(edit: HWND, dpi: i32) -> (HFONT, i32) {
    let font_face = wide("Segoe UI");
    let font_height = -scale_for_dpi(18, dpi).max(12);
    let font = CreateFontW(
        font_height,
        0,
        0,
        0,
        FW_NORMAL as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET as u32,
        OUT_DEFAULT_PRECIS as u32,
        CLIP_DEFAULT_PRECIS as u32,
        CLEARTYPE_QUALITY as u32,
        (DEFAULT_PITCH | FF_DONTCARE) as u32,
        font_face.as_ptr(),
    );
    let mut line_height = scale_for_dpi(26, dpi);
    if !font.is_null() {
        let dc = GetDC(edit);
        if !dc.is_null() {
            let previous = SelectObject(dc, font as _);
            let mut metrics = TEXTMETRICW::default();
            if GetTextMetricsW(dc, &mut metrics) != 0 {
                // 预留少量余量兼容 CJK 回退字形（微软雅黑）的实际行高，避免末行被裁切。
                line_height =
                    (metrics.tmHeight + metrics.tmExternalLeading + scale_for_dpi(4, dpi))
                        .max(line_height);
            }
            SelectObject(dc, previous);
            ReleaseDC(edit, dc);
        }
    }
    (font, line_height)
}

unsafe fn adjust_win_quick_input_height(state: &WindowState) {
    let lines = (SendMessageW(state.edit, EM_GETLINECOUNT, 0, 0) as i32).max(1);
    let resize_target = {
        let mut guard = state.mutable.borrow_mut();
        let desired = (lines * guard.line_height + guard.margin * 2 + scale_for_dpi(12, guard.dpi))
            .clamp(guard.min_height, guard.max_height);
        if desired == guard.current_height {
            None
        } else {
            guard.current_height = desired;
            Some((guard.width, desired))
        }
    };
    if let Some((width, desired)) = resize_target {
        // 仅在高度真正变化时调整外框，子 EDIT 尺寸由 WM_SIZE 统一更新，避免每次按键双重重绘闪烁。
        // 0x0002 = SWP_NOMOVE, 0x0010 = SWP_NOACTIVATE
        SetWindowPos(
            state.parent,
            HWND_TOPMOST,
            0,
            0,
            width,
            desired,
            0x0002 | 0x0010,
        );
    }
}

unsafe fn hide_win_quick_input(state: &WindowState) {
    SetWindowTextW(state.edit, wide("").as_ptr());
    ShowWindow(state.parent, SW_HIDE);
}

unsafe fn win_cursor_line(edit: HWND) -> (i32, i32) {
    let mut start: u32 = 0;
    let mut end: u32 = 0;
    SendMessageW(
        edit,
        EM_GETSEL,
        (&mut start as *mut u32) as WPARAM,
        (&mut end as *mut u32) as LPARAM,
    );
    let current = SendMessageW(edit, EM_LINEFROMCHAR, end as WPARAM, 0) as i32;
    let total = (SendMessageW(edit, EM_GETLINECOUNT, 0, 0) as i32).max(1);
    (current, total)
}

unsafe extern "system" fn parent_window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_CLOSE {
        let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowState;
        if !state.is_null() {
            hide_win_quick_input(&*state);
        } else {
            ShowWindow(hwnd, SW_HIDE);
        }
        return 0;
    }
    if message == WM_COMMAND && ((wparam >> 16) as u16) == EN_CHANGE {
        let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowState;
        if !state.is_null() {
            adjust_win_quick_input_height(&*state);
        }
    }
    if message == WM_SIZE {
        let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowState;
        if !state.is_null() {
            let width = (lparam as u32 & 0xffff) as i32;
            let height = ((lparam as u32 >> 16) & 0xffff) as i32;
            let margin = (*state).mutable.borrow().margin;
            MoveWindow(
                (*state).edit,
                margin,
                margin,
                (width - margin * 2).max(0),
                (height - margin * 2).max(0),
                1,
            );
        }
    }
    if message == WM_NCDESTROY {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
    }
    DefWindowProcW(hwnd, message, wparam, lparam)
}

unsafe extern "system" fn edit_window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let mut state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowState;
    if state_ptr.is_null() {
        state_ptr = GetWindowLongPtrW(GetParent(hwnd), GWLP_USERDATA) as *const WindowState;
    }
    if state_ptr.is_null() {
        return DefWindowProcW(hwnd, message, wparam, lparam);
    }
    let state = &*state_ptr;
    if message == WM_CHAR {
        // Enter、Shift+Enter、Ctrl+Enter(0x0A) 与 Esc 均在 WM_KEYDOWN 显式处理，屏蔽 WM_CHAR 避免双换行或蜂鸣。
        let ch = wparam as u16;
        if ch == VK_RETURN || ch == 0x0A || ch == VK_ESCAPE {
            return 0;
        }
    }
    if message == WM_KEYDOWN {
        let shift_down = GetKeyState(VK_SHIFT as i32) < 0;
        let ctrl_or_alt_down =
            GetKeyState(VK_CONTROL as i32) < 0 || GetKeyState(VK_MENU as i32) < 0;
        match wparam as u16 {
            VK_RETURN if !shift_down && !ctrl_or_alt_down => {
                let text = window_text(hwnd).replace("\r\n", "\n");
                if !text.is_empty() {
                    let copied = match copy_text(&text) {
                        Ok(()) => true,
                        Err(error) => {
                            eprintln!("devtools-workerd: failed to copy quick input: {error}");
                            false
                        }
                    };
                    {
                        let mut guard = state.mutable.borrow_mut();
                        guard.history.push(text.clone());
                        if guard.history.len() > MAX_LOADED_HISTORY {
                            let excess = guard.history.len() - MAX_LOADED_HISTORY;
                            guard.history.drain(..excess);
                        }
                        guard.history_cursor = guard.history.len();
                    }
                    let result = state.proxy.send_event(UserEvent::QuickInputSubmitted {
                        text,
                        already_copied: copied,
                    });
                    if result.is_err() {
                        eprintln!("devtools-workerd: failed to queue native quick input");
                    }
                }
                hide_win_quick_input(state);
                return 0;
            }
            VK_RETURN if shift_down && !ctrl_or_alt_down => {
                let newline = wide("\r\n");
                SendMessageW(hwnd, EM_REPLACESEL, 1, newline.as_ptr() as LPARAM);
                adjust_win_quick_input_height(state);
                return 0;
            }
            VK_RETURN => {
                return 0;
            }
            VK_ESCAPE => {
                hide_win_quick_input(state);
                return 0;
            }
            VK_UP => {
                let (line, _) = win_cursor_line(hwnd);
                if line == 0 {
                    let next_text = {
                        let mut guard = state.mutable.borrow_mut();
                        if guard.history.is_empty() {
                            None
                        } else {
                            guard.history_cursor = guard.history_cursor.saturating_sub(1);
                            Some(guard.history[guard.history_cursor].replace('\n', "\r\n"))
                        }
                    };
                    if let Some(value) = next_text {
                        let encoded = wide(&value);
                        SetWindowTextW(hwnd, encoded.as_ptr());
                        let len = (encoded.len().saturating_sub(1)) as WPARAM;
                        SendMessageW(hwnd, EM_SETSEL, len, len as LPARAM);
                        adjust_win_quick_input_height(state);
                        return 0;
                    }
                }
            }
            VK_DOWN => {
                let (line, total) = win_cursor_line(hwnd);
                if line + 1 >= total {
                    let next_text = {
                        let mut guard = state.mutable.borrow_mut();
                        if guard.history.is_empty() {
                            None
                        } else {
                            guard.history_cursor =
                                (guard.history_cursor + 1).min(guard.history.len());
                            Some(
                                guard
                                    .history
                                    .get(guard.history_cursor)
                                    .map_or_else(String::new, |text| text.replace('\n', "\r\n")),
                            )
                        }
                    };
                    if let Some(value) = next_text {
                        let encoded = wide(&value);
                        SetWindowTextW(hwnd, encoded.as_ptr());
                        let len = (encoded.len().saturating_sub(1)) as WPARAM;
                        SendMessageW(hwnd, EM_SETSEL, len, len as LPARAM);
                        adjust_win_quick_input_height(state);
                        return 0;
                    }
                }
            }
            _ => {}
        }
    }
    if message == WM_NCDESTROY {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
    }
    CallWindowProcW(state.old_edit_proc, hwnd, message, wparam, lparam)
}

fn bounded_geometry(settings: &Settings) -> (i32, i32, i32, i32, i32, i32, i32) {
    unsafe {
        let mut cursor = POINT::default();
        GetCursorPos(&mut cursor);
        let monitor = MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
        let dpi = monitor_dpi(monitor);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let requested_width =
            scale_for_dpi(settings.quick_input_width.clamp(240, 1600) as i32, dpi);
        let requested_height =
            scale_for_dpi(settings.quick_input_height.clamp(40, 240) as i32, dpi);
        let max_auto = scale_for_dpi(QUICK_INPUT_MAX_AUTO_HEIGHT, dpi).max(requested_height);
        let margin = scale_for_dpi(8, dpi).max(4);
        let pad = scale_for_dpi(12, dpi);
        if GetMonitorInfoW(monitor, &mut info) == 0 {
            return (
                cursor.x,
                cursor.y,
                requested_width,
                requested_height,
                max_auto,
                margin,
                dpi,
            );
        }
        let work = info.rcWork;
        let width = requested_width.min((work.right - work.left - pad * 2).max(240));
        let min_height = requested_height.min((work.bottom - work.top - pad * 2).max(40));
        let max_height = (((work.bottom - work.top) * 45) / 100).clamp(min_height, max_auto);
        let x = cursor.x.min(work.right - width - pad).max(work.left + pad);
        let y = (cursor.y + scale_for_dpi(16, dpi))
            .min(work.bottom - min_height - pad)
            .max(work.top + pad);
        (x, y, width, min_height, max_height, margin, dpi)
    }
}

fn window_text(hwnd: HWND) -> String {
    unsafe {
        let length = GetWindowTextLengthW(hwnd);
        let mut value = vec![0u16; length as usize + 1];
        let copied = GetWindowTextW(hwnd, value.as_mut_ptr(), value.len() as i32);
        String::from_utf16_lossy(&value[..copied as usize])
    }
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}
