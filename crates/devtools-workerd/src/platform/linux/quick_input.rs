//! Linux 原生快速输入窗口：无边框一体化 GTK TextView 多行卡片，支持自动增高、
//! 亮/暗主题跟随、可靠前台置顶（含最小化恢复）与安全 IME 预编辑处理，不创建 WebView。

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use devtools_core::Settings;
use gtk::prelude::*;
use gtk::{gdk, glib};
use tao::event_loop::EventLoopProxy;

use super::input_method::{prefer_fcitx5_im_module, switch_input_method_async};
use super::quick_input_layout::{
    adjust_window_height, apply_theme_class, bounded_geometry, enable_rgba_visual, env_var_present,
    footer_hint, install_quick_input_css, is_wayland, placeholder, LayoutBounds,
    WINDOW_VERTICAL_CHROME,
};
use crate::quick_input::MAX_LOADED_HISTORY;
use crate::UserEvent;

/// 跨事件回调共享的运行态标志，避免为每个信号单独克隆多份 Rc。
#[derive(Default)]
struct QuickInputState {
    in_preedit: Cell<bool>,
    is_iconified: Cell<bool>,
    resize_pending: Cell<bool>,
    pending_im_switch: RefCell<Option<String>>,
    /// Wayland 重映射期间暂存的草稿与光标偏移；防止在 idle 执行前极速连按快捷键丢失草稿。
    pending_remap_draft: RefCell<Option<(String, i32)>>,
    im_switch_generation: Cell<u64>,
    layout_bounds: Cell<LayoutBounds>,
}

#[derive(Clone)]
struct QuickInputUi {
    window: gtk::Window,
    scroller: gtk::ScrolledWindow,
    text_view: gtk::TextView,
    placeholder_label: gtk::Label,
    state: Rc<QuickInputState>,
}

/// Linux 原生快速输入窗口使用无边框 GTK TextView 卡片，不创建 WebView。
pub struct QuickInputWindow {
    ui: QuickInputUi,
    hint_label: gtk::Label,
    history: Rc<RefCell<Vec<String>>>,
    history_cursor: Rc<Cell<usize>>,
}

impl QuickInputWindow {
    pub fn new(
        proxy: EventLoopProxy<UserEvent>,
        initial_history: Vec<String>,
    ) -> Result<Self, String> {
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_title("DevTools Quick Input");
        window.set_icon_name(Some("org.loveyu.DevTools"));
        window.set_decorated(false);
        // KDE KWin Wayland 对未声明 CSD 的 GTK3 顶层窗口会强制附加服务端标题栏（SSD）；
        // 挂载 0px 不可见 EventBox 触发 gdk_wayland_window_announce_csd() 彻底消除系统标题栏。
        if window.display().backend().is_wayland() {
            let empty_titlebar = gtk::EventBox::new();
            empty_titlebar.set_visible_window(false);
            empty_titlebar.set_size_request(0, 0);
            empty_titlebar
                .style_context()
                .add_class("devtools-quick-input-titlebar");
            window.set_titlebar(Some(&empty_titlebar));
        }
        enable_rgba_visual(&window);
        window.set_keep_above(true);
        window.set_accept_focus(true);
        window.set_focus_on_map(true);
        window.set_skip_pager_hint(true);
        window.set_skip_taskbar_hint(true);
        window.set_type_hint(gdk::WindowTypeHint::Dialog);
        window.set_default_size(560, 84);
        window.set_resizable(true);
        window.set_position(gtk::WindowPosition::Mouse);
        window.style_context().add_class("devtools-quick-input");
        install_quick_input_css();

        let text_view = gtk::TextView::new();
        // GTK3 内置 im-wayland.so（zwp_text_input_v3）在 KWin + Fcitx5 下存在预编辑 serial 失步缺陷，
        // 会导致首字母卡在粗体下划线预编辑且光标落到字母前方；启动后台线程探测到 Fcitx5 存活且
        // 用户未显式指定 GTK_IM_MODULE 时优先选用 fcitx5-frontend-gtk3，缺失时静默回落默认模块。
        if is_wayland() && !env_var_present("GTK_IM_MODULE") && prefer_fcitx5_im_module() {
            text_view.set_property("im-module", "fcitx");
        }
        text_view.set_wrap_mode(gtk::WrapMode::WordChar);
        text_view.set_accepts_tab(false);
        text_view.set_hexpand(true);
        text_view.set_vexpand(true);
        text_view.set_top_margin(14);
        text_view.set_bottom_margin(12);
        text_view.set_left_margin(16);
        text_view.set_right_margin(16);
        // GTK3 CSS 不支持 line-height，改由 TextView 原生像素行距属性控制。
        text_view.set_pixels_above_lines(2);
        text_view.set_pixels_below_lines(2);
        text_view.set_pixels_inside_wrap(3);
        text_view
            .style_context()
            .add_class("devtools-quick-input-view");

        let state = Rc::new(QuickInputState::default());

        let state_watch = Rc::clone(&state);
        window.connect_window_state_event(move |_, event| {
            state_watch.is_iconified.set(
                event
                    .new_window_state()
                    .contains(gdk::WindowState::ICONIFIED),
            );
            glib::Propagation::Proceed
        });

        let delete_state = Rc::clone(&state);
        let delete_view = text_view.clone();
        window.connect_delete_event(move |window, _| {
            hide_quick_input_window(window, &delete_view, &delete_state);
            glib::Propagation::Stop
        });

        let scroller = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroller.set_shadow_type(gtk::ShadowType::None);
        // 禁止滚动容器自身获取焦点，防止 Tab 键把焦点切出输入框造成输入法上下文中断。
        scroller.set_can_focus(false);
        scroller.set_hexpand(true);
        scroller.set_vexpand(true);
        scroller
            .style_context()
            .add_class("devtools-quick-input-scroll");
        scroller.add(&text_view);

        let placeholder_label = gtk::Label::new(None);
        placeholder_label.set_halign(gtk::Align::Start);
        placeholder_label.set_valign(gtk::Align::Start);
        // 禁止 show_all() 覆写占位符显隐，避免保留草稿重映射时把占位符叠绘到草稿上方。
        placeholder_label.set_no_show_all(true);
        // 与 TextView 内边距和行上留白对齐，并向右错开 4px 避免紧贴光标。
        placeholder_label.set_margin_top(16);
        placeholder_label.set_margin_start(20);
        placeholder_label.set_margin_end(16);
        placeholder_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        placeholder_label.set_sensitive(false);
        placeholder_label
            .style_context()
            .add_class("devtools-quick-input-placeholder");

        let overlay = gtk::Overlay::new();
        overlay.set_hexpand(true);
        overlay.set_vexpand(true);
        overlay.add(&scroller);
        overlay.add_overlay(&placeholder_label);
        overlay.set_overlay_pass_through(&placeholder_label, true);

        let hint_label = gtk::Label::new(None);
        hint_label.set_halign(gtk::Align::Start);
        hint_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        hint_label
            .style_context()
            .add_class("devtools-quick-input-hint");

        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        footer.set_hexpand(true);
        footer
            .style_context()
            .add_class("devtools-quick-input-footer");
        footer.pack_start(&hint_label, true, true, 0);

        // 底部提示栏兼作无边框浮窗拖动把手，左键拖拽即可移开遮挡。
        let footer_wrap = gtk::EventBox::new();
        footer_wrap.set_visible_window(false);
        footer_wrap
            .style_context()
            .add_class("devtools-quick-input-footer-wrap");
        footer_wrap.add(&footer);
        let drag_window = window.clone();
        footer_wrap.connect_button_press_event(move |_, event| {
            if event.button() == 1 {
                let (root_x, root_y) = event.root();
                drag_window.begin_move_drag(1, root_x as i32, root_y as i32, event.time());
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });

        let card = gtk::Box::new(gtk::Orientation::Vertical, 0);
        card.set_hexpand(true);
        card.set_vexpand(true);
        card.style_context().add_class("devtools-quick-input-card");
        card.pack_start(&overlay, true, true, 0);
        card.pack_end(&footer_wrap, false, false, 0);
        window.add(&card);

        let history = Rc::new(RefCell::new(initial_history));
        let history_cursor = Rc::new(Cell::new(history.borrow().len()));

        // 等窗口真正变为前台激活且文本视图获焦后再切输入法（延迟 80ms 待输入法上下文激活完成），
        // 避免在 grab_focus 早于 wl_keyboard.enter 时提前消费 pending_im_switch。
        let focus_in_state = Rc::clone(&state);
        let focus_in_window = window.clone();
        text_view.connect_focus_in_event(move |view, _| {
            try_schedule_pending_im_switch(&focus_in_window, view, &focus_in_state);
            glib::Propagation::Proceed
        });

        let active_state = Rc::clone(&state);
        let active_view = text_view.clone();
        window.connect_is_active_notify(move |win| {
            if win.is_active() {
                try_schedule_pending_im_switch(win, &active_view, &active_state);
            }
        });

        let focus_out_state = Rc::clone(&state);
        let focus_out_label = placeholder_label.clone();
        text_view.connect_focus_out_event(move |view, _| {
            if focus_out_state.in_preedit.replace(false) {
                update_placeholder_visibility(view, &focus_out_label, false);
            }
            glib::Propagation::Proceed
        });

        // 跟踪输入法预编辑状态并仅更新占位符显隐；
        // 避免在预编辑击键期间反复 resize 顶层窗口触发 Wayland configure。
        let preedit_state = Rc::clone(&state);
        let preedit_label = placeholder_label.clone();
        text_view.connect_preedit_changed(move |view, preedit| {
            let active = !preedit.is_empty();
            preedit_state.in_preedit.set(active);
            update_placeholder_visibility(view, &preedit_label, active);
        });

        if let Some(buffer) = text_view.buffer() {
            let change_state = Rc::clone(&state);
            let change_label = placeholder_label.clone();
            let change_window = window.clone();
            let change_scroller = scroller.clone();
            let change_view = text_view.clone();
            buffer.connect_changed(move |_| {
                update_placeholder_visibility(
                    &change_view,
                    &change_label,
                    change_state.in_preedit.get(),
                );
                schedule_adjust_window_height(
                    &change_window,
                    &change_scroller,
                    &change_view,
                    &change_state,
                );
            });
        }

        let key_window = window.clone();
        let key_history = Rc::clone(&history);
        let key_cursor = Rc::clone(&history_cursor);
        let key_state = Rc::clone(&state);
        let key_proxy = proxy;
        text_view.connect_key_press_event(move |view, event| {
            if key_state.in_preedit.get() {
                return glib::Propagation::Proceed;
            }
            let key = event.keyval();
            let modifiers = event.state();
            let has_shift = modifiers.contains(gdk::ModifierType::SHIFT_MASK);
            let has_ctrl_or_alt = modifiers.intersects(
                gdk::ModifierType::CONTROL_MASK
                    | gdk::ModifierType::MOD1_MASK
                    | gdk::ModifierType::SUPER_MASK,
            );

            if key == gdk::keys::constants::Escape {
                hide_quick_input_window(&key_window, view, &key_state);
                return glib::Propagation::Stop;
            }

            if (key == gdk::keys::constants::Return || key == gdk::keys::constants::KP_Enter)
                && !has_shift
                && !has_ctrl_or_alt
            {
                let text = buffer_text(view);
                if !text.is_empty() {
                    let copied = match super::copy_text(&text) {
                        Ok(()) => true,
                        Err(error) => {
                            eprintln!("devtools-workerd: failed to copy quick input: {error}");
                            false
                        }
                    };
                    let mut list = key_history.borrow_mut();
                    list.push(text.clone());
                    if list.len() > MAX_LOADED_HISTORY {
                        let excess = list.len() - MAX_LOADED_HISTORY;
                        list.drain(..excess);
                    }
                    key_cursor.set(list.len());
                    drop(list);
                    let _ = key_proxy.send_event(UserEvent::QuickInputSubmitted {
                        text,
                        already_copied: copied,
                    });
                }
                hide_quick_input_window(&key_window, view, &key_state);
                return glib::Propagation::Stop;
            }

            let values = key_history.borrow();
            if key == gdk::keys::constants::Up && !values.is_empty() && cursor_on_first_line(view) {
                let next = key_cursor.get().saturating_sub(1);
                key_cursor.set(next);
                set_buffer_text(view, &values[next]);
                return glib::Propagation::Stop;
            }
            if key == gdk::keys::constants::Down && !values.is_empty() && cursor_on_last_line(view)
            {
                let next = (key_cursor.get() + 1).min(values.len());
                key_cursor.set(next);
                set_buffer_text(view, values.get(next).map_or("", String::as_str));
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });

        Ok(Self {
            ui: QuickInputUi {
                window,
                scroller,
                text_view,
                placeholder_label,
                state,
            },
            hint_label,
            history,
            history_cursor,
        })
    }

    pub fn show(&self, settings: &Settings) {
        let ui = &self.ui;
        apply_theme_class(&ui.window, settings.theme);
        ui.placeholder_label
            .set_text(placeholder(settings.language));
        self.hint_label.set_text(footer_hint(settings.language));

        let configured_im = settings.quick_input_im.trim();
        let target_im = (!configured_im.is_empty()).then(|| configured_im.to_owned());
        ui.state
            .im_switch_generation
            .set(ui.state.im_switch_generation.get().wrapping_add(1));

        if ui.window.is_visible() {
            if ui.state.in_preedit.replace(false) {
                update_placeholder_visibility(&ui.text_view, &ui.placeholder_label, false);
            }
            let iconified = ui.state.is_iconified.get() || window_state_is_iconified(&ui.window);
            let needs_remap = iconified || !ui.window.is_active() || !ui.text_view.has_focus();

            // Wayland 下 KWin 不允许已最小化或后台 surface 通过 present() 抢回前台；
            // 通过 hide() 销毁旧 xdg_toplevel 并在下一帧重新 show_all()（不调用 unrealize，
            // 避免拆毁 GtkTextView 的 IM 上下文），同时把草稿暂存到 state 防止连按丢失。
            if is_wayland() && needs_remap {
                let draft = buffer_text(&ui.text_view);
                let cursor_offset = buffer_cursor_offset(&ui.text_view);
                let expected_gen = ui.state.im_switch_generation.get();
                *ui.state.pending_im_switch.borrow_mut() = target_im;
                *ui.state.pending_remap_draft.borrow_mut() = Some((draft, cursor_offset));
                ui.state.is_iconified.set(false);
                ui.state.resize_pending.set(false);
                ui.window.hide();

                let remap_ui = ui.clone();
                let settings = settings.clone();
                glib::idle_add_local_once(move || {
                    if remap_ui.state.im_switch_generation.get() != expected_gen {
                        return;
                    }
                    let (draft, cursor) = remap_ui
                        .state
                        .pending_remap_draft
                        .borrow_mut()
                        .take()
                        .unwrap_or_else(|| (String::new(), 0));
                    present_fresh_window(&remap_ui, &settings, &draft, Some(cursor));
                });
                return;
            }

            if iconified {
                ui.window.deiconify();
                ui.state.is_iconified.set(false);
            }
            if ui.window.is_active() && ui.text_view.has_focus() {
                *ui.state.pending_im_switch.borrow_mut() = None;
                if let Some(im) = target_im {
                    switch_input_method_async(im);
                }
            } else {
                *ui.state.pending_im_switch.borrow_mut() = target_im;
            }
            bring_to_front(&ui.window, &ui.text_view);
            return;
        }

        ui.state.in_preedit.set(false);
        ui.state.is_iconified.set(false);
        ui.state.resize_pending.set(false);
        *ui.state.pending_im_switch.borrow_mut() = target_im;
        if let Some((draft, cursor)) = ui.state.pending_remap_draft.borrow_mut().take() {
            present_fresh_window(ui, settings, &draft, Some(cursor));
            return;
        }
        self.history_cursor.set(self.history.borrow().len());
        present_fresh_window(ui, settings, "", None);
    }
}

fn present_fresh_window(
    ui: &QuickInputUi,
    settings: &Settings,
    initial_text: &str,
    cursor_offset: Option<i32>,
) {
    let (bounds, position) = bounded_geometry(settings);
    ui.state.layout_bounds.set(bounds);
    ui.window.set_keep_above(true);
    ui.window.stick();
    ui.window.set_default_size(bounds.width, bounds.min_height);
    ui.window.set_size_request(bounds.width, bounds.min_height);
    let min_content = (bounds.min_height - WINDOW_VERTICAL_CHROME).max(36);
    let max_content = (bounds.max_height - WINDOW_VERTICAL_CHROME).max(min_content);
    ui.scroller.set_min_content_height(min_content);
    ui.scroller.set_max_content_height(max_content);
    ui.window.resize(bounds.width, bounds.min_height);
    if let Some((x, y)) = position {
        ui.window.move_(x, y);
    } else {
        ui.window.set_position(gtk::WindowPosition::Mouse);
    }
    set_buffer_text(&ui.text_view, initial_text);
    if let Some(offset) = cursor_offset {
        restore_cursor_offset(&ui.text_view, offset);
    }
    ui.window.show_all();
    update_placeholder_visibility(&ui.text_view, &ui.placeholder_label, false);
    if !initial_text.is_empty() {
        schedule_adjust_window_height(&ui.window, &ui.scroller, &ui.text_view, &ui.state);
    }
    bring_to_front(&ui.window, &ui.text_view);
}

fn try_schedule_pending_im_switch(
    window: &gtk::Window,
    text_view: &gtk::TextView,
    state: &Rc<QuickInputState>,
) {
    if !window.is_visible() || !window.is_active() || !text_view.has_focus() {
        return;
    }
    let Some(target_im) = state.pending_im_switch.borrow_mut().take() else {
        return;
    };
    let expected_gen = state.im_switch_generation.get();
    let timer_state = Rc::clone(state);
    let timer_window = window.clone();
    let timer_view = text_view.clone();
    glib::timeout_add_local_once(Duration::from_millis(80), move || {
        if timer_state.im_switch_generation.get() == expected_gen
            && timer_window.is_visible()
            && timer_window.is_active()
            && timer_view.has_focus()
        {
            switch_input_method_async(target_im);
        }
    });
}

fn window_state_is_iconified(window: &gtk::Window) -> bool {
    window
        .window()
        .is_some_and(|gdk_win| gdk_win.state().contains(gdk::WindowState::ICONIFIED))
}

fn hide_quick_input_window(
    window: &gtk::Window,
    text_view: &gtk::TextView,
    state: &QuickInputState,
) {
    state
        .im_switch_generation
        .set(state.im_switch_generation.get().wrapping_add(1));
    *state.pending_im_switch.borrow_mut() = None;
    *state.pending_remap_draft.borrow_mut() = None;
    state.in_preedit.set(false);
    state.is_iconified.set(false);
    set_buffer_text(text_view, "");
    // Wayland 下 window.hide() 已会释放 xdg_toplevel 并在下次 show_all() 重建；
    // 不再调用 unrealize() 与 reset_im_context()，避免拆毁 GtkTextView 的 IM 上下文。
    window.hide();
}

fn bring_to_front(window: &gtk::Window, text_view: &gtk::TextView) {
    window.set_keep_above(true);
    window.present();
    text_view.grab_focus();
    let idle_window = window.clone();
    let idle_view = text_view.clone();
    glib::idle_add_local_once(move || {
        if idle_window.is_visible() && !idle_window.is_active() {
            idle_window.set_keep_above(true);
            idle_window.present();
        }
        if idle_window.is_visible() && !idle_view.has_focus() {
            idle_view.grab_focus();
        }
    });
}

fn buffer_text(view: &gtk::TextView) -> String {
    let Some(buffer) = view.buffer() else {
        return String::new();
    };
    let (start, end) = buffer.bounds();
    buffer
        .text(&start, &end, false)
        .map_or_else(String::new, |value| value.to_string())
}

fn buffer_cursor_offset(view: &gtk::TextView) -> i32 {
    let Some(buffer) = view.buffer() else {
        return 0;
    };
    let Some(mark) = buffer.get_insert() else {
        return 0;
    };
    buffer.iter_at_mark(&mark).offset()
}

fn restore_cursor_offset(view: &gtk::TextView, offset: i32) {
    if let Some(buffer) = view.buffer() {
        let clamped = offset.clamp(0, buffer.char_count());
        let iter = buffer.iter_at_offset(clamped);
        buffer.place_cursor(&iter);
    }
}

fn set_buffer_text(view: &gtk::TextView, text: &str) {
    if let Some(buffer) = view.buffer() {
        buffer.set_text(text);
        let end = buffer.end_iter();
        buffer.place_cursor(&end);
    }
}

fn update_placeholder_visibility(view: &gtk::TextView, label: &gtk::Label, in_preedit: bool) {
    let empty = view.buffer().is_none_or(|buffer| buffer.char_count() == 0);
    label.set_visible(empty && !in_preedit);
}

fn cursor_on_first_line(view: &gtk::TextView) -> bool {
    let Some(buffer) = view.buffer() else {
        return true;
    };
    let Some(mark) = buffer.get_insert() else {
        return true;
    };
    buffer.iter_at_mark(&mark).line() == 0
}

fn cursor_on_last_line(view: &gtk::TextView) -> bool {
    let Some(buffer) = view.buffer() else {
        return true;
    };
    let Some(mark) = buffer.get_insert() else {
        return true;
    };
    let line = buffer.iter_at_mark(&mark).line();
    let total = buffer.line_count().max(1);
    line + 1 >= total
}

/// 将高度重算合并推迟到 GTK 布局验证后的 idle 阶段，避免折行测量滞后一拍。
fn schedule_adjust_window_height(
    window: &gtk::Window,
    scroller: &gtk::ScrolledWindow,
    text_view: &gtk::TextView,
    state: &Rc<QuickInputState>,
) {
    if !window.is_visible() || state.resize_pending.replace(true) {
        return;
    }
    let window = window.clone();
    let scroller = scroller.clone();
    let text_view = text_view.clone();
    let state = Rc::clone(state);
    glib::idle_add_local_once(move || {
        state.resize_pending.set(false);
        adjust_window_height(&window, &scroller, &text_view, state.layout_bounds.get());
    });
}

#[cfg(test)]
mod tests {
    use super::super::quick_input_layout::QUICK_INPUT_CSS;
    use super::*;

    /// GTK3 要求所有初始化与控件操作在同一线程串行执行，因此将 CSS 解析与
    /// `no_show_all` 占位符回归合并到单个测试中，避免并行 `cargo test` 跨线程触发 GTK 崩溃。
    #[test]
    fn gtk3_css_parses_and_placeholder_stays_hidden_with_draft() {
        if gtk::init().is_err() {
            return;
        }
        let provider = gtk::CssProvider::new();
        provider
            .load_from_data(QUICK_INPUT_CSS.as_bytes())
            .expect("GTK3 CssProvider 应能无错解析 QUICK_INPUT_CSS");

        let container = gtk::Overlay::new();
        let text_view = gtk::TextView::new();
        let placeholder_label = gtk::Label::new(Some("输入内容…"));
        placeholder_label.set_no_show_all(true);
        container.add(&text_view);
        container.add_overlay(&placeholder_label);

        set_buffer_text(&text_view, "draft");
        container.show_all();
        update_placeholder_visibility(&text_view, &placeholder_label, false);
        assert!(!placeholder_label.is_visible());

        set_buffer_text(&text_view, "");
        update_placeholder_visibility(&text_view, &placeholder_label, false);
        assert!(placeholder_label.is_visible());
    }
}
