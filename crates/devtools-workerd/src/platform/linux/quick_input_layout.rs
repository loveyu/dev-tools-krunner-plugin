//! Linux 快速输入窗口的布局、样式、主题与文案辅助函数。

use devtools_core::{LanguageMode, Settings, ThemeMode};
use gtk::gdk;
use gtk::prelude::*;

use super::resolve_language;

pub(super) const QUICK_INPUT_CSS: &str = include_str!("quick_input.css");

const FOOTER_CHROME_HEIGHT: i32 = 28;
const CARD_BORDER_CHROME: i32 = 2;
pub(super) const WINDOW_VERTICAL_CHROME: i32 = FOOTER_CHROME_HEIGHT + CARD_BORDER_CHROME;
const WINDOW_HORIZONTAL_CHROME: i32 = CARD_BORDER_CHROME;
const MAX_AUTO_HEIGHT: i32 = 440;

/// 窗口自动增高所需的布局边界：(宽度, 最小高度, 最大高度, X11 工作区顶/底边界)。
#[derive(Clone, Copy, Default)]
pub(super) struct LayoutBounds {
    pub(super) width: i32,
    pub(super) min_height: i32,
    pub(super) max_height: i32,
    pub(super) x11_workarea_y: Option<(i32, i32)>,
}

pub(super) fn enable_rgba_visual(window: &gtk::Window) {
    if let Some(visual) = GtkWindowExt::screen(window).and_then(|screen| screen.rgba_visual()) {
        window.set_visual(Some(&visual));
    }
    window.set_app_paintable(true);
}

pub(super) fn apply_theme_class(window: &gtk::Window, theme: ThemeMode) {
    let context = window.style_context();
    if resolve_is_dark(theme) {
        context.remove_class("devtools-qi-light");
        context.add_class("devtools-qi-dark");
    } else {
        context.remove_class("devtools-qi-dark");
        context.add_class("devtools-qi-light");
    }
}

fn resolve_is_dark(theme: ThemeMode) -> bool {
    match theme {
        ThemeMode::Dark => true,
        ThemeMode::Light => false,
        ThemeMode::System => gtk::Settings::default().is_some_and(|gtk_settings| {
            gtk_settings.is_gtk_application_prefer_dark_theme()
                || gtk_settings
                    .gtk_theme_name()
                    .is_some_and(|name| name.to_ascii_lowercase().contains("dark"))
        }),
    }
}

pub(super) fn install_quick_input_css() {
    let provider = gtk::CssProvider::new();
    match provider.load_from_data(QUICK_INPUT_CSS.as_bytes()) {
        Ok(()) => {
            if let Some(screen) = gdk::Screen::default() {
                gtk::StyleContext::add_provider_for_screen(
                    &screen,
                    &provider,
                    gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
                );
            }
        }
        Err(error) => {
            eprintln!("devtools-workerd: failed to load quick input CSS: {error}");
        }
    }
}

pub(super) fn adjust_window_height(
    window: &gtk::Window,
    scroller: &gtk::ScrolledWindow,
    text_view: &gtk::TextView,
    bounds: LayoutBounds,
) {
    if !window.is_visible() {
        return;
    }
    let inner_width = (bounds.width - WINDOW_HORIZONTAL_CHROME).max(160);
    let (_, natural_height) = text_view.preferred_height_for_width(inner_width);
    let desired = clamp_auto_height(
        natural_height + WINDOW_VERTICAL_CHROME,
        bounds.min_height,
        bounds.max_height,
    );
    let (_, current_height) = window.size();
    if (desired - current_height).abs() >= 2 {
        scroller.set_min_content_height((desired - WINDOW_VERTICAL_CHROME).max(36));
        window.resize(bounds.width, desired);
        if let Some((top, bottom)) = bounds.x11_workarea_y {
            let (x, y) = window.position();
            let max_y = (bottom - desired - 12).max(top + 12);
            if y > max_y {
                window.move_(x, max_y);
            }
        }
    }
}

pub(super) fn clamp_auto_height(desired: i32, min_height: i32, max_height: i32) -> i32 {
    desired.clamp(min_height, max_height.max(min_height))
}

pub(super) fn bounded_geometry(settings: &Settings) -> (LayoutBounds, Option<(i32, i32)>) {
    let requested_width = settings.quick_input_width.clamp(240, 1600) as i32;
    let requested_input_height = settings.quick_input_height.clamp(40, 240) as i32;
    let requested_height = requested_input_height + FOOTER_CHROME_HEIGHT;
    let default_max = MAX_AUTO_HEIGHT.max(requested_height);
    let default_bounds = LayoutBounds {
        width: requested_width,
        min_height: requested_height,
        max_height: default_max,
        x11_workarea_y: None,
    };
    let Some(display) = gdk::Display::default() else {
        return (default_bounds, None);
    };
    let Some(pointer) = display.default_seat().and_then(|seat| seat.pointer()) else {
        return (default_bounds, None);
    };
    let (_, pointer_x, pointer_y) = pointer.position();
    let Some(monitor) = display.monitor_at_point(pointer_x, pointer_y) else {
        return (default_bounds, None);
    };
    let workarea = monitor.workarea();
    let width = requested_width.min((workarea.width() - 24).max(240));
    let min_height = requested_height.min((workarea.height() - 24).max(68));
    let max_height =
        ((workarea.height() * 45) / 100).clamp(min_height, MAX_AUTO_HEIGHT.max(min_height));
    if is_wayland() {
        return (
            LayoutBounds {
                width,
                min_height,
                max_height,
                x11_workarea_y: None,
            },
            None,
        );
    }
    let top = workarea.y();
    let bottom = workarea.y() + workarea.height();
    let x = pointer_x
        .min(workarea.x() + workarea.width() - width - 12)
        .max(workarea.x() + 12);
    let y = (pointer_y + 16).min(bottom - min_height - 12).max(top + 12);
    (
        LayoutBounds {
            width,
            min_height,
            max_height,
            x11_workarea_y: Some((top, bottom)),
        },
        Some((x, y)),
    )
}

pub(super) fn is_wayland() -> bool {
    let has_wayland = env_var_present("WAYLAND_DISPLAY");
    if !has_wayland {
        return false;
    }
    !gdk_backend_forces_x11(std::env::var("GDK_BACKEND").ok().as_deref())
}

fn gdk_backend_forces_x11(backend: Option<&str>) -> bool {
    let Some(value) = backend else {
        return false;
    };
    value
        .split(',')
        .map(str::trim)
        .find(|item| !item.is_empty())
        .is_some_and(|first| first.eq_ignore_ascii_case("x11"))
}

pub(super) fn env_var_present(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|value| !value.is_empty())
}

pub(super) fn placeholder(language: LanguageMode) -> &'static str {
    match resolve_language(language) {
        LanguageMode::SimplifiedChinese => "输入内容…",
        LanguageMode::TraditionalChinese => "輸入內容…",
        LanguageMode::System | LanguageMode::English => "Type something…",
    }
}

pub(super) fn footer_hint(language: LanguageMode) -> &'static str {
    match resolve_language(language) {
        LanguageMode::SimplifiedChinese => {
            "Enter 复制并关闭  ·  Shift+Enter 换行  ·  ↑↓ 历史  ·  Esc 关闭"
        }
        LanguageMode::TraditionalChinese => {
            "Enter 複製並關閉  ·  Shift+Enter 換行  ·  ↑↓ 歷史  ·  Esc 關閉"
        }
        LanguageMode::System | LanguageMode::English => {
            "Enter copy & close  ·  Shift+Enter newline  ·  ↑↓ history  ·  Esc close"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_multiline_and_clipboard_action() {
        assert!(footer_hint(LanguageMode::SimplifiedChinese).contains("Shift+Enter"));
        assert!(footer_hint(LanguageMode::TraditionalChinese).contains("Shift+Enter"));
        assert!(footer_hint(LanguageMode::English).contains("Shift+Enter"));
        assert!(!placeholder(LanguageMode::SimplifiedChinese).is_empty());
    }

    #[test]
    fn clamps_auto_height_within_bounds() {
        assert_eq!(clamp_auto_height(30, 84, 360), 84);
        assert_eq!(clamp_auto_height(180, 84, 360), 180);
        assert_eq!(clamp_auto_height(600, 84, 360), 360);
    }

    #[test]
    fn parses_comma_separated_gdk_backend_list() {
        assert!(gdk_backend_forces_x11(Some("x11")));
        assert!(gdk_backend_forces_x11(Some("x11,wayland")));
        assert!(!gdk_backend_forces_x11(Some("wayland,x11")));
        assert!(!gdk_backend_forces_x11(None));
    }

    #[test]
    fn quick_input_css_omits_unsupported_line_height() {
        assert!(!QUICK_INPUT_CSS.contains("line-height"));
    }
}
