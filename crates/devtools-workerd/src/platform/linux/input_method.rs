//! Linux 桌面输入法探测与切换：优先使用 Fcitx5 D-Bus 控制器，未运行 Fcitx5 时受控回落至 IBus。

use std::collections::HashMap;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use devtools_core::InputMethodOption;
use wait_timeout::ChildExt;
use zbus::blocking::{Connection, Proxy};

use super::{configure_isolated_command, terminate_child_process};

const IM_COMMAND_TIMEOUT: Duration = Duration::from_secs(2);

/// 启动后台探测缓存的 Fcitx5 存活状态，避免在 GTK 主线程构造 QuickInput 时同步发 D-Bus RPC。
static FCITX5_DETECTED: AtomicBool = AtomicBool::new(false);

/// 返回启动后台探测是否检测到 Fcitx5 运行（O(1) 无阻塞）。
pub fn prefer_fcitx5_im_module() -> bool {
    FCITX5_DETECTED.load(Ordering::Acquire)
}

/// 查询当前 Linux 桌面已配置的输入法列表（用于设置页下拉选择）。
pub fn available_input_methods() -> Vec<InputMethodOption> {
    let Ok(connection) = Connection::session() else {
        FCITX5_DETECTED.store(false, Ordering::Release);
        return Vec::new();
    };
    if let Some(options) = list_fcitx5_input_methods(&connection) {
        FCITX5_DETECTED.store(true, Ordering::Release);
        return options;
    }
    FCITX5_DETECTED.store(false, Ordering::Release);
    if dbus_name_has_owner_on(&connection, "org.freedesktop.IBus") {
        return list_ibus_input_methods();
    }
    Vec::new()
}

/// 在后台线程切换 Linux 输入法：优先直连已运行的 Fcitx5 D-Bus 控制器（零子进程开销），
/// 未运行 Fcitx5 时仅在 `org.freedesktop.IBus` 存活时带 2 秒超时调用 `ibus engine`。
pub fn switch_input_method_async(im_name: String) {
    thread::spawn(move || {
        let Ok(connection) = Connection::session() else {
            return;
        };
        if try_switch_fcitx5_dbus(&connection, &im_name) {
            return;
        }
        if !im_name.eq_ignore_ascii_case("auto")
            && dbus_name_has_owner_on(&connection, "org.freedesktop.IBus")
        {
            let mut command = Command::new("ibus");
            command
                .args(["engine", &im_name])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            configure_isolated_command(&mut command);
            if let Ok(mut child) = command.spawn() {
                if !matches!(child.wait_timeout(IM_COMMAND_TIMEOUT), Ok(Some(_))) {
                    terminate_child_process(&mut child);
                }
            }
        }
    });
}

fn dbus_name_has_owner_on(connection: &Connection, bus_name: &str) -> bool {
    let Ok(dbus_proxy) = Proxy::new(
        connection,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
    ) else {
        return false;
    };
    dbus_proxy
        .call::<_, _, bool>("NameHasOwner", &(bus_name,))
        .unwrap_or(false)
}

fn try_switch_fcitx5_dbus(connection: &Connection, im_name: &str) -> bool {
    if !dbus_name_has_owner_on(connection, "org.fcitx.Fcitx5") {
        return false;
    }
    let Ok(controller) = Proxy::new(
        connection,
        "org.fcitx.Fcitx5",
        "/controller",
        "org.fcitx.Fcitx.Controller1",
    ) else {
        return false;
    };
    let result = if im_name.eq_ignore_ascii_case("auto") {
        controller.call::<_, _, ()>("Activate", &())
    } else {
        let set_result = controller.call::<_, _, ()>("SetCurrentIM", &(im_name,));
        // 若目标是具体输入法（非纯键盘布局），再确认一次激活状态，避免 Fcitx5 停留在 Inactive(1)。
        if set_result.is_ok() && !im_name.starts_with("keyboard-") {
            if let Ok(state) = controller.call::<_, _, i32>("State", &()) {
                if state != 2 {
                    let _ = controller.call::<_, _, ()>("Activate", &());
                }
            }
        }
        set_result
    };
    if let Err(error) = result {
        eprintln!("devtools-workerd: failed to switch Fcitx5 input method '{im_name}': {error}");
    }
    true
}

fn list_fcitx5_input_methods(connection: &Connection) -> Option<Vec<InputMethodOption>> {
    if !dbus_name_has_owner_on(connection, "org.fcitx.Fcitx5") {
        return None;
    }
    let controller = Proxy::new(
        connection,
        "org.fcitx.Fcitx5",
        "/controller",
        "org.fcitx.Fcitx.Controller1",
    )
    .ok()?;
    let group: String = controller.call("CurrentInputMethodGroup", &()).ok()?;
    let (_layout, group_ims): (String, Vec<(String, String)>) =
        controller.call("InputMethodGroupInfo", &(group,)).ok()?;
    let available: Vec<(String, String, String, String, String, String, bool)> = controller
        .call("AvailableInputMethods", &())
        .unwrap_or_default();
    let mut labels = HashMap::with_capacity(available.len());
    for (unique_name, native_name, name, _, _, _, _) in available {
        let display = if !native_name.trim().is_empty() {
            native_name
        } else if !name.trim().is_empty() {
            name
        } else {
            unique_name.clone()
        };
        labels.insert(unique_name, display);
    }
    let options = group_ims
        .into_iter()
        .filter(|(id, _)| !id.trim().is_empty())
        .map(|(id, _)| {
            let label = labels.get(&id).cloned().unwrap_or_else(|| id.clone());
            InputMethodOption { id, label }
        })
        .collect();
    Some(options)
}

fn list_ibus_input_methods() -> Vec<InputMethodOption> {
    let mut command = Command::new("ibus");
    command
        .arg("list-engine")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    configure_isolated_command(&mut command);
    let Ok(mut child) = command.spawn() else {
        return Vec::new();
    };
    let Some(stdout) = child.stdout.take() else {
        terminate_child_process(&mut child);
        return Vec::new();
    };
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.take(128 * 1024).read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    match child.wait_timeout(IM_COMMAND_TIMEOUT) {
        Ok(Some(status)) if status.success() => {}
        _ => {
            terminate_child_process(&mut child);
            return Vec::new();
        }
    }
    let Ok(bytes) = rx.recv_timeout(Duration::from_millis(500)) else {
        return Vec::new();
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return Vec::new();
    };
    let mut options = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("language:") {
            continue;
        }
        if let Some((id, label)) = trimmed.split_once(" - ") {
            let id = id.trim();
            let label = label.trim();
            if !id.is_empty() {
                options.push(InputMethodOption {
                    id: id.to_owned(),
                    label: if label.is_empty() {
                        id.to_owned()
                    } else {
                        label.to_owned()
                    },
                });
            }
        }
    }
    options
}
