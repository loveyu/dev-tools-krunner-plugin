use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;

use devtools_core::{InputMethodOption, Settings};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};

use crate::global_shortcut::ShortcutManager;
use crate::ipc::{parse_web_request, WebRequest};
use crate::media_processor::{MediaProcessingResult, MediaProcessor};
use crate::metadata_processor::{MetadataProcessingResult, MetadataProcessor};
use crate::native_converter::{NativeConversionResult, NativeConverter};
use crate::platform::{self, TrayManager};
use crate::quick_input::HistoryStore;
use crate::registry::ToolRegistry;
use crate::settings::SettingsStore;
use crate::window_manager::WindowManager;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShortcutApplyMode {
    Startup,
    UserUpdate,
    Rollback,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ShortcutTarget {
    global_shortcut_enabled: bool,
    global_shortcut: String,
    quick_input_enabled: bool,
    quick_input_shortcut: String,
}

impl ShortcutTarget {
    fn from_settings(settings: &Settings) -> Self {
        Self {
            global_shortcut_enabled: settings.global_shortcut_enabled,
            global_shortcut: settings.global_shortcut.clone(),
            quick_input_enabled: settings.quick_input_enabled,
            quick_input_shortcut: settings.quick_input_shortcut.clone(),
        }
    }
}

/// 应用层事件不携带任何平台实现类型。
pub enum UserEvent {
    OpenLauncher,
    OpenQuickInput,
    QuickInputSubmitted {
        text: String,
        /// Linux/Windows 原生窗口在隐藏前持焦点时已写入剪贴板，避免隐藏失焦后重复覆盖。
        already_copied: bool,
    },
    OpenJson(String),
    OpenConvert(String),
    OpenOcr,
    OpenBarcode,
    OpenImageCompress,
    OpenImageEditor,
    OpenWatermark,
    OpenCrypto,
    OpenMetadata,
    OpenColor,
    OpenSettings,
    WebMessage(String),
    NativeConversionFinished(NativeConversionResult),
    MediaProcessingFinished(MediaProcessingResult),
    MetadataPathPicked {
        request_id: String,
        path: Option<PathBuf>,
    },
    MetadataProcessingFinished(MetadataProcessingResult),
    ColorPickingFinished(crate::ColorPickResult),
    /// 后台刷新到的桌面输入法列表；仅在列表实际变化时推送前端，避免阻塞主事件循环。
    InputMethodsRefreshed(Vec<InputMethodOption>),
    /// 后台快捷键注册的结果；携带代次防止过时回调覆写较新的设置状态。
    ShortcutApplied {
        generation: u64,
        next: Box<Settings>,
        result: Result<(), String>,
        mode: ShortcutApplyMode,
    },
    Restart,
    Quit,
}

enum SettingsUpdateOutcome {
    Committed(Settings),
    PendingShortcut { committed_base: Option<Settings> },
}

/// Worker 生命周期与业务事件的统一编排入口。
pub struct Application;

impl Application {
    pub fn run() -> Result<(), Box<dyn std::error::Error>> {
        // global_hotkey 依赖的环境变量必须先于一切线程启动设置（见 prepare_environment 注释）。
        ShortcutManager::prepare_environment();
        let arguments = std::env::args().skip(1).collect::<Vec<_>>();
        let open_settings = arguments.iter().any(|argument| argument == "--settings");
        let open_launcher = arguments.iter().any(|argument| argument == "--launcher");
        let open_quick_input = arguments.iter().any(|argument| argument == "--quick-input");
        if open_settings && platform::request_existing_worker("OpenSettings") {
            return Ok(());
        }
        if open_launcher && platform::request_existing_worker("OpenLauncher") {
            return Ok(());
        }
        if open_quick_input && platform::request_existing_worker("OpenQuickInput") {
            return Ok(());
        }

        platform::ensure_display_available()?;
        let mut event_loop_builder = EventLoopBuilder::<UserEvent>::with_user_event();
        platform::configure_event_loop(&mut event_loop_builder);
        let event_loop = event_loop_builder.build();
        let proxy = event_loop.create_proxy();
        let store = SettingsStore::from_environment()?;
        let mut current_settings = store.load();
        let executable = std::env::current_exe()?;
        if let Err(error) = store.sync_autostart(current_settings.autostart, &executable) {
            eprintln!("devtools-workerd: failed to sync autostart entry: {error}");
        }

        // 并行启动三组外部工具探测与输入法列表探测，避免启动阶段串行等待子进程阻塞 D-Bus 注册。
        let (native_converter, media_processor, metadata_processor, mut input_methods) =
            thread::scope(|scope| {
                let converter_proxy = proxy.clone();
                let media_proxy = proxy.clone();
                let metadata_proxy = proxy.clone();
                let converter_task = scope.spawn(move || NativeConverter::start(converter_proxy));
                let media_task = scope.spawn(move || MediaProcessor::start(media_proxy));
                let metadata_task = scope.spawn(move || MetadataProcessor::start(metadata_proxy));
                let im_task = scope.spawn(platform::available_input_methods);
                (
                    converter_task
                        .join()
                        .expect("native converter startup probe should not panic"),
                    media_task
                        .join()
                        .expect("media processor startup probe should not panic"),
                    metadata_task
                        .join()
                        .expect("metadata processor startup probe should not panic"),
                    im_task
                        .join()
                        .expect("input method startup probe should not panic"),
                )
            });
        let history_store = HistoryStore::from_environment()?;
        let windows = WindowManager::new(
            &event_loop,
            proxy.clone(),
            current_settings.clone(),
            native_converter.capabilities().clone(),
            media_processor.capabilities().clone(),
            metadata_processor.capabilities().clone(),
            input_methods.clone(),
            history_store.load(),
        )?;
        let mut tray = TrayManager::new(proxy.clone());
        if let Err(error) = tray.set_visible(current_settings.show_tray, current_settings.language)
        {
            eprintln!("devtools-workerd: failed to create tray icon: {error}");
            current_settings.show_tray = false;
        }

        let mut shortcut = ShortcutManager::new(proxy.clone())?;
        let mut shortcut_generation: u64 = 0;
        let mut pending_shortcut_target: Option<ShortcutTarget> = None;
        let mut stale_shortcut_bound = false;
        let mut metadata_pick_active = false;
        let mut color_pick_active = false;
        if let Err(error) = shortcut.validate(&current_settings) {
            eprintln!("devtools-workerd: invalid global shortcut settings: {error}");
            current_settings.global_shortcut_enabled = false;
            current_settings.quick_input_enabled = false;
        } else {
            shortcut_generation = shortcut_generation.wrapping_add(1);
            pending_shortcut_target = Some(ShortcutTarget::from_settings(&current_settings));
            if let Err(error) = submit_shortcut_apply(
                &mut shortcut,
                proxy.clone(),
                shortcut_generation,
                current_settings.clone(),
                ShortcutApplyMode::Startup,
            ) {
                pending_shortcut_target = None;
                eprintln!(
                    "devtools-workerd: failed to schedule global shortcut registration: {error}"
                );
            }
        }

        let registry = Arc::new(ToolRegistry::standard());
        let webview_ready = Arc::new(AtomicBool::new(false));
        let input_methods_refreshing = Arc::new(AtomicBool::new(false));
        let mut ipc_guard = Some(platform::start_ipc(
            proxy.clone(),
            registry,
            Arc::clone(&webview_ready),
        )?);
        eprintln!("devtools-workerd: ready");

        if open_settings {
            windows.open_settings(current_settings.clone(), &input_methods);
        }
        if open_launcher {
            windows.open_launcher();
        }
        if open_quick_input {
            eprintln!("devtools-workerd: opening native quick input");
            windows.open_quick_input(&current_settings);
        }

        event_loop.run(move |event, _target, control_flow| {
            let _keep_ipc_alive = &ipc_guard;
            *control_flow = ControlFlow::Wait;
            match event {
                Event::UserEvent(UserEvent::OpenLauncher) => windows.open_launcher(),
                Event::UserEvent(UserEvent::OpenQuickInput) => {
                    windows.open_quick_input(&current_settings)
                }
                Event::UserEvent(UserEvent::QuickInputSubmitted {
                    text,
                    already_copied,
                }) => {
                    eprintln!("devtools-workerd: native quick input submitted");
                    if let Err(error) = history_store.append(&text) {
                        eprintln!("devtools-workerd: failed to save quick input history: {error}");
                    }
                    if !already_copied {
                        if let Err(error) = windows.copy_to_clipboard(&text) {
                            eprintln!("devtools-workerd: failed to copy quick input: {error}");
                        }
                    }
                }
                Event::UserEvent(UserEvent::OpenJson(payload)) => windows.open_json(&payload),
                Event::UserEvent(UserEvent::OpenConvert(payload)) => windows.open_convert(&payload),
                Event::UserEvent(UserEvent::OpenOcr) => windows.open_ocr(),
                Event::UserEvent(UserEvent::OpenBarcode) => windows.open_barcode(),
                Event::UserEvent(UserEvent::OpenImageCompress) => windows.open_image_compress(),
                Event::UserEvent(UserEvent::OpenImageEditor) => windows.open_image_editor(),
                Event::UserEvent(UserEvent::OpenWatermark) => windows.open_watermark(),
                Event::UserEvent(UserEvent::OpenCrypto) => windows.open_crypto(),
                Event::UserEvent(UserEvent::OpenMetadata) => windows.open_metadata(),
                Event::UserEvent(UserEvent::OpenColor) => windows.open_color(),
                Event::UserEvent(UserEvent::OpenSettings) => {
                    windows.open_settings(current_settings.clone(), &input_methods);
                    refresh_input_methods_async(&proxy, &input_methods_refreshing);
                }
                Event::UserEvent(UserEvent::WebMessage(payload)) => {
                    match parse_web_request(&payload) {
                        Ok(WebRequest::FrontendReady) => {
                            webview_ready.store(true, Ordering::Release);
                            windows.mark_frontend_ready();
                        }
                        Ok(WebRequest::ClipboardWrite { text }) => {
                            if let Err(error) = windows.copy_to_clipboard(&text) {
                                eprintln!("devtools-workerd: failed to copy webview text: {error}");
                            }
                        }
                        Ok(WebRequest::OpenExternal { url }) => {
                            if let Err(error) = platform::open_external_url(&url) {
                                eprintln!("devtools-workerd: failed to open external url: {error}");
                            }
                        }
                        Ok(WebRequest::NativeConvert {
                            request_id,
                            format,
                            direction,
                            payload,
                        }) => {
                            if let Err(error) = native_converter.submit(
                                request_id.clone(),
                                format,
                                direction,
                                payload,
                            ) {
                                windows.send_native_conversion_result(
                                    &NativeConversionResult::error(request_id, error),
                                );
                            }
                        }
                        Ok(WebRequest::MediaProcess {
                            request_id,
                            operation,
                            image_base64,
                            mime_type,
                            options,
                        }) => {
                            if let Err(error) = media_processor.submit(
                                request_id.clone(),
                                operation,
                                image_base64,
                                mime_type,
                                options,
                            ) {
                                windows.send_media_processing_result(
                                    &MediaProcessingResult::error(request_id, error),
                                );
                            }
                        }
                        Ok(WebRequest::MetadataPick { request_id }) => {
                            if metadata_pick_active {
                                windows.send_metadata_processing_result(
                                    &MetadataProcessingResult::cancelled(request_id),
                                );
                            } else {
                                metadata_pick_active = true;
                                // 将原生文件选择对话框放到后台线程执行，并用 catch_unwind 保证异常必回包。
                                let pick_proxy = proxy.clone();
                                thread::spawn(move || {
                                    let path =
                                        std::panic::catch_unwind(platform::pick_metadata_path)
                                            .unwrap_or_else(|_| {
                                                eprintln!(
                                                "devtools-workerd: metadata file dialog panicked"
                                            );
                                                None
                                            });
                                    let _ = pick_proxy.send_event(UserEvent::MetadataPathPicked {
                                        request_id,
                                        path,
                                    });
                                });
                            }
                        }
                        Ok(WebRequest::MetadataImage {
                            request_id,
                            image_base64,
                            mime_type,
                        }) => {
                            if let Err(error) = metadata_processor.submit_image(
                                request_id.clone(),
                                image_base64,
                                mime_type,
                                current_settings.metadata_backend,
                            ) {
                                windows.send_metadata_processing_result(
                                    &MetadataProcessingResult::error(request_id, error),
                                );
                            }
                        }
                        Ok(WebRequest::ColorPick { request_id }) => {
                            if color_pick_active {
                                windows.send_color_pick_result(&crate::ColorPickResult::cancelled(
                                    request_id,
                                ));
                            } else {
                                color_pick_active = true;
                                windows.hide();
                                platform::start_screen_color_picker(request_id, proxy.clone());
                            }
                        }
                        Ok(WebRequest::SettingsGet) => {
                            windows.send_settings(current_settings.clone(), None, &input_methods);
                            refresh_input_methods_async(&proxy, &input_methods_refreshing);
                        }
                        Ok(WebRequest::WindowHide) => windows.hide(),
                        Ok(WebRequest::SettingsUpdate { settings: next }) => {
                            match schedule_settings_update(
                                &store,
                                &executable,
                                &mut tray,
                                &mut shortcut,
                                &proxy,
                                &mut shortcut_generation,
                                &mut pending_shortcut_target,
                                &current_settings,
                                next,
                            ) {
                                Ok(SettingsUpdateOutcome::Committed(committed)) => {
                                    // 非快捷键设置同步落盘后必须立即刷新内存态并回推前端，
                                    // 清除旧错误并让元数据/快速输入等模块立刻生效。
                                    current_settings = committed;
                                    windows.send_settings(
                                        current_settings.clone(),
                                        None,
                                        &input_methods,
                                    );
                                }
                                Ok(SettingsUpdateOutcome::PendingShortcut { committed_base }) => {
                                    if let Some(committed) = committed_base {
                                        current_settings = committed;
                                        windows.send_settings(
                                            current_settings.clone(),
                                            None,
                                            &input_methods,
                                        );
                                    }
                                }
                                Err(error) => {
                                    eprintln!(
                                        "devtools-workerd: failed to update settings: {error}"
                                    );
                                    windows.send_settings(
                                        current_settings.clone(),
                                        Some(&error),
                                        &input_methods,
                                    );
                                }
                            }
                        }
                        Err(error) => {
                            eprintln!("devtools-workerd: invalid webview IPC request: {error}")
                        }
                    }
                }
                Event::UserEvent(UserEvent::NativeConversionFinished(result)) => {
                    windows.send_native_conversion_result(&result);
                }
                Event::UserEvent(UserEvent::MediaProcessingFinished(result)) => {
                    windows.send_media_processing_result(&result);
                }
                Event::UserEvent(UserEvent::MetadataPathPicked { request_id, path }) => {
                    metadata_pick_active = false;
                    if let Some(path) = path {
                        if let Err(error) = metadata_processor.submit(
                            request_id.clone(),
                            path,
                            current_settings.metadata_backend,
                        ) {
                            windows.send_metadata_processing_result(
                                &MetadataProcessingResult::error(request_id, error),
                            );
                        }
                    } else {
                        windows.send_metadata_processing_result(
                            &MetadataProcessingResult::cancelled(request_id),
                        );
                    }
                }
                Event::UserEvent(UserEvent::MetadataProcessingFinished(result)) => {
                    windows.send_metadata_processing_result(&result);
                }
                Event::UserEvent(UserEvent::ColorPickingFinished(result)) => {
                    color_pick_active = false;
                    windows.restore();
                    windows.send_color_pick_result(&result);
                }
                Event::UserEvent(UserEvent::InputMethodsRefreshed(refreshed)) => {
                    if refreshed != input_methods {
                        input_methods = refreshed;
                        windows.send_settings(current_settings.clone(), None, &input_methods);
                    }
                }
                Event::UserEvent(UserEvent::ShortcutApplied {
                    generation,
                    next,
                    result,
                    mode,
                }) => {
                    if generation != shortcut_generation {
                        if result.is_ok() {
                            if pending_shortcut_target.is_some() {
                                // 记录过期代次已在底层生效：若最新在途绑定最终失败，需触发 Rollback 收敛回 current_settings。
                                stale_shortcut_bound = true;
                            } else if shortcuts_differ(&current_settings, &next) {
                                shortcut.record_outcome(&next, false);
                                shortcut_generation = shortcut_generation.wrapping_add(1);
                                pending_shortcut_target =
                                    Some(ShortcutTarget::from_settings(&current_settings));
                                let _ = submit_shortcut_apply(
                                    &mut shortcut,
                                    proxy.clone(),
                                    shortcut_generation,
                                    current_settings.clone(),
                                    ShortcutApplyMode::Rollback,
                                );
                            }
                        }
                        return;
                    }
                    pending_shortcut_target = None;
                    match (mode, result) {
                        (ShortcutApplyMode::UserUpdate, Ok(())) => {
                            stale_shortcut_bound = false;
                            let previous = current_settings.clone();
                            let merged = merge_shortcut_fields(&previous, &next);
                            shortcut.record_outcome(&merged, true);
                            match commit_settings(
                                &store,
                                &executable,
                                &mut tray,
                                &previous,
                                &merged,
                            ) {
                                Ok(()) => {
                                    current_settings = merged;
                                    windows.send_settings(
                                        current_settings.clone(),
                                        None,
                                        &input_methods,
                                    );
                                }
                                Err(error) => {
                                    eprintln!(
                                        "devtools-workerd: failed to update settings: {error}"
                                    );
                                    shortcut_generation = shortcut_generation.wrapping_add(1);
                                    pending_shortcut_target =
                                        Some(ShortcutTarget::from_settings(&previous));
                                    let _ = submit_shortcut_apply(
                                        &mut shortcut,
                                        proxy.clone(),
                                        shortcut_generation,
                                        previous,
                                        ShortcutApplyMode::Rollback,
                                    );
                                    windows.send_settings(
                                        current_settings.clone(),
                                        Some(&error),
                                        &input_methods,
                                    );
                                }
                            }
                        }
                        (ShortcutApplyMode::Startup | ShortcutApplyMode::Rollback, Ok(())) => {
                            stale_shortcut_bound = false;
                            shortcut.record_outcome(&next, true);
                        }
                        (ShortcutApplyMode::Startup, Err(error)) => {
                            stale_shortcut_bound = false;
                            shortcut.record_outcome(&next, false);
                            eprintln!(
                                "devtools-workerd: failed to register global shortcut: {error}"
                            );
                            current_settings.global_shortcut_enabled = false;
                            current_settings.quick_input_enabled = false;
                            windows.send_settings(
                                current_settings.clone(),
                                Some(&error),
                                &input_methods,
                            );
                        }
                        (ShortcutApplyMode::UserUpdate, Err(error)) => {
                            shortcut.record_outcome(&next, false);
                            eprintln!(
                                "devtools-workerd: failed to register global shortcut: {error}"
                            );
                            if stale_shortcut_bound {
                                stale_shortcut_bound = false;
                                shortcut_generation = shortcut_generation.wrapping_add(1);
                                pending_shortcut_target =
                                    Some(ShortcutTarget::from_settings(&current_settings));
                                let _ = submit_shortcut_apply(
                                    &mut shortcut,
                                    proxy.clone(),
                                    shortcut_generation,
                                    current_settings.clone(),
                                    ShortcutApplyMode::Rollback,
                                );
                            }
                            windows.send_settings(
                                current_settings.clone(),
                                Some(&error),
                                &input_methods,
                            );
                        }
                        (ShortcutApplyMode::Rollback, Err(error)) => {
                            stale_shortcut_bound = false;
                            shortcut.record_outcome(&next, false);
                            eprintln!(
                                "devtools-workerd: failed to rollback global shortcut: {error}"
                            );
                            windows.send_settings(
                                current_settings.clone(),
                                Some(&error),
                                &input_methods,
                            );
                        }
                    }
                }
                Event::UserEvent(UserEvent::Restart) => {
                    shortcut.unregister_all();
                    tray.shutdown();
                    // Windows 重启不走 exec()，必须先 drop IpcGuard 释放命名事件，避免新进程命中 ERROR_ALREADY_EXISTS 退出。
                    ipc_guard.take();
                    platform::restart(&executable);
                }
                Event::UserEvent(UserEvent::Quit) => {
                    shortcut.unregister_all();
                    tray.shutdown();
                    ipc_guard.take();
                    std::process::exit(0);
                }
                Event::WindowEvent {
                    event: WindowEvent::CloseRequested,
                    window_id,
                    ..
                } if window_id == windows.id() => windows.hide(),
                _ => {}
            }
        });
    }
}

/// 处理设置更新：先分离并同步提交非快捷键字段差异；若快捷键有变化且与当前在途目标不同，
/// 再排队快捷键注册，彻底避免等待 Wayland 授权期间修改主题/语言/后端被丢弃或触发二次授权弹窗。
#[allow(clippy::too_many_arguments)]
fn schedule_settings_update(
    store: &SettingsStore,
    executable: &Path,
    tray: &mut TrayManager,
    shortcut: &mut ShortcutManager,
    proxy: &EventLoopProxy<UserEvent>,
    shortcut_generation: &mut u64,
    pending_shortcut_target: &mut Option<ShortcutTarget>,
    previous: &Settings,
    next: Settings,
) -> Result<SettingsUpdateOutcome, String> {
    validate_settings(&next)?;
    let requested_target = ShortcutTarget::from_settings(&next);
    let cancels_pending_shortcut = pending_shortcut_target
        .as_ref()
        .is_some_and(|pending| *pending != requested_target);
    if shortcuts_differ(previous, &next) || cancels_pending_shortcut {
        shortcut.validate(&next)?;
        let non_shortcut_next = merge_shortcut_fields(&next, previous);
        let committed_base = if non_shortcut_next != *previous {
            commit_settings(store, executable, tray, previous, &non_shortcut_next)?;
            Some(non_shortcut_next)
        } else {
            None
        };
        if pending_shortcut_target.as_ref() == Some(&requested_target) {
            return Ok(SettingsUpdateOutcome::PendingShortcut { committed_base });
        }
        *shortcut_generation = shortcut_generation.wrapping_add(1);
        *pending_shortcut_target = Some(requested_target);
        if let Err(error) = submit_shortcut_apply(
            shortcut,
            proxy.clone(),
            *shortcut_generation,
            next,
            ShortcutApplyMode::UserUpdate,
        ) {
            *pending_shortcut_target = None;
            return Err(error);
        }
        return Ok(SettingsUpdateOutcome::PendingShortcut { committed_base });
    }
    commit_settings(store, executable, tray, previous, &next)?;
    Ok(SettingsUpdateOutcome::Committed(next))
}

/// 提交一次快捷键注册，结果经用户事件回传。
fn refresh_input_methods_async(proxy: &EventLoopProxy<UserEvent>, in_flight: &Arc<AtomicBool>) {
    if in_flight
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let proxy = proxy.clone();
    let guard_flag = Arc::clone(in_flight);
    thread::spawn(move || {
        let refreshed = std::panic::catch_unwind(platform::available_input_methods);
        guard_flag.store(false, Ordering::Release);
        if let Ok(options) = refreshed {
            let _ = proxy.send_event(UserEvent::InputMethodsRefreshed(options));
        }
    });
}

fn submit_shortcut_apply(
    shortcut: &mut ShortcutManager,
    proxy: EventLoopProxy<UserEvent>,
    generation: u64,
    next: Settings,
    mode: ShortcutApplyMode,
) -> Result<(), String> {
    let next = Box::new(next);
    let snapshot = (*next).clone();
    shortcut.apply_async(snapshot, move |result| {
        let _ = proxy.send_event(UserEvent::ShortcutApplied {
            generation,
            next,
            result,
            mode,
        });
    })
}

fn merge_shortcut_fields(base: &Settings, source: &Settings) -> Settings {
    let mut merged = base.clone();
    merged.global_shortcut_enabled = source.global_shortcut_enabled;
    merged.global_shortcut = source.global_shortcut.clone();
    merged.quick_input_enabled = source.quick_input_enabled;
    merged.quick_input_shortcut = source.quick_input_shortcut.clone();
    merged
}

/// 完成设置持久化与托盘同步；不涉及快捷键。
fn commit_settings(
    store: &SettingsStore,
    executable: &Path,
    tray: &mut TrayManager,
    previous: &Settings,
    next: &Settings,
) -> Result<(), String> {
    store
        .apply(previous, next, executable)
        .map_err(|error| error.to_string())?;
    if let Err(error) = tray.set_visible(next.show_tray, next.language) {
        let _ = store.apply(next, previous, executable);
        return Err(error.to_string());
    }
    Ok(())
}

/// 快捷键相关字段是否有变化。
fn shortcuts_differ(previous: &Settings, next: &Settings) -> bool {
    previous.global_shortcut_enabled != next.global_shortcut_enabled
        || previous.global_shortcut != next.global_shortcut
        || previous.quick_input_enabled != next.quick_input_enabled
        || previous.quick_input_shortcut != next.quick_input_shortcut
}

fn validate_settings(settings: &Settings) -> Result<(), String> {
    if !(240..=1600).contains(&settings.quick_input_width) {
        return Err("quick input width must be between 240 and 1600".to_owned());
    }
    if !(40..=240).contains(&settings.quick_input_height) {
        return Err("quick input height must be between 40 and 240".to_owned());
    }
    let im = settings.quick_input_im.trim();
    if im.len() > 64 || im.starts_with('-') || im.chars().any(|ch| ch.is_control()) {
        return Err("quick input method name is invalid".to_owned());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_quick_input_dimensions() {
        let mut settings = Settings::default();
        assert!(validate_settings(&settings).is_ok());

        settings.quick_input_width = 239;
        assert_eq!(
            validate_settings(&settings).expect_err("过小宽度应拒绝"),
            "quick input width must be between 240 and 1600"
        );
        settings.quick_input_width = 560;
        settings.quick_input_height = 241;
        assert_eq!(
            validate_settings(&settings).expect_err("过大高度应拒绝"),
            "quick input height must be between 40 and 240"
        );
    }

    #[test]
    fn merges_only_shortcut_fields_preserving_concurrent_changes() {
        let base = Settings {
            show_tray: false,
            quick_input_width: 720,
            ..Settings::default()
        };
        let source = Settings {
            global_shortcut_enabled: true,
            global_shortcut: "Ctrl+Alt+KeyK".to_owned(),
            quick_input_enabled: true,
            quick_input_shortcut: "Ctrl+Alt+KeyQ".to_owned(),
            ..Settings::default()
        };

        let merged = merge_shortcut_fields(&base, &source);
        assert!(!merged.show_tray);
        assert_eq!(merged.quick_input_width, 720);
        assert!(merged.global_shortcut_enabled);
        assert_eq!(merged.global_shortcut, "Ctrl+Alt+KeyK");
        assert!(merged.quick_input_enabled);
        assert_eq!(merged.quick_input_shortcut, "Ctrl+Alt+KeyQ");
    }
}
