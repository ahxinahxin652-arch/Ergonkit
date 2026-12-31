//! Ergonkit 主程序入口
//!
//! @description 负责 Panic 紧急解钩与崩溃落盘注册、单实例互斥、配置加载迁移、异步日志初始化、
//!              系统托盘与全局热键宿主装配、普通/快速截图与贴图分发、按需设置窗调度及纯事件驱动优雅退出（零 unsafe）
//! @author Ahxin
//! @date 2026-12-29

#![forbid(unsafe_code)]
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::cell::RefCell;
use std::panic;
use std::rc::Rc;
use std::thread;

use ergonkit_core::common::{ErgonError, LogDomain, LogLevel};
use ergonkit_core::screenshot::CaptureMode;
use ergonkit_features::screenshot::PinWindowManager;
use ergonkit_features::settings::{
    build_shared_state, open_or_activate_settings_window, AppSharedState,
};
use ergonkit_platform::diagnostics::{
    sample_resource_health, trim_working_set_if_idle, AsyncLogger,
};
use ergonkit_platform::hooks::emergency_unhook_all;
use ergonkit_platform::win32::{
    detect_system_language, enumerate_monitors, load_locale_on_demand, load_or_init_config,
    open_in_explorer, run_tray_host_loop, AppPaths, ComGuard, HostEvent, HostEventHandler,
    HostRuntimeContext, HotkeyAction, SingleInstanceGuard, SystemClock, TrayMenuCommand,
};

const APP_VERSION: &str = env!("ERGONKIT_VERSION");
const APP_VERSION_CODE_STR: &str = env!("ERGONKIT_VERSION_CODE");

fn main() {
    let version_code = APP_VERSION_CODE_STR.parse::<u32>().unwrap_or(1);

    // 1. 优先安装基础 Panic 安全钩子：第一时间卸载全局低级钩子，彻底防止鼠标假死
    install_panic_hook(None);

    // 2. 初始化单线程 COM 单元（供 Shell / Direct2D / WIC / UIA 使用）
    let _com_guard = ComGuard::init_sta().ok();

    // 3. 单实例互斥校验（重复启动时自动唤醒已有实例并直接退出）
    let _single_instance = match SingleInstanceGuard::acquire_or_notify_existing() {
        Ok(guard) => guard,
        Err(ErgonError::AlreadyRunning) => return,
        Err(_) => return,
    };

    // 4. 解析数据与日志目录（开发期自动落在仓库 .logs/，便携版同目录，标准版 %LOCALAPPDATA%\Ergonkit）
    let paths = match AppPaths::resolve_and_prepare() {
        Ok(p) => p,
        Err(_) => return,
    };

    // 5. 启动无锁有界异步日志线程（先以默认 INFO 启动，读取配置后立即热同步）
    let logger_guard = AsyncLogger::start(paths.logs_dir.clone(), LogLevel::Info, 5, 5);
    let logger = logger_guard.logger();
    install_panic_hook(Some(logger.clone()));

    let clock = SystemClock::new();
    let config = load_or_init_config(&paths, &clock, &logger);
    logger.set_level(config.logging.level);

    // 按需仅加载当前唯一激活语言资源包（默认跟随系统语言，无法识别时回退 English）
    let active_lang = config.general.language.unwrap_or_else(detect_system_language);
    let (catalog, locale_source) = load_locale_on_demand(active_lang, &paths.data_dir);
    logger.log(
        LogLevel::Info,
        LogDomain::Ui,
        &format!(
            "locale_loaded lang={} auto={} source={} arena_bytes={}",
            active_lang.code(),
            config.general.language.is_none(),
            locale_source.as_str(),
            catalog.heap_bytes()
        ),
    );
    let locale = Rc::new(RefCell::new(catalog));

    let monitors = enumerate_monitors();
    let boot_health = sample_resource_health();
    logger.log(
        LogLevel::Info,
        LogDomain::App,
        &format!(
            "started version=v{APP_VERSION} code={version_code} portable={} monitors={} working_set_kb={} gdi={} user={}",
            paths.is_portable,
            monitors.len(),
            boot_health.working_set_kb,
            boot_health.gdi_objects,
            boot_health.user_objects
        ),
    );

    let initial_paused = config.general.global_paused;
    let shared = build_shared_state(
        APP_VERSION,
        version_code,
        config,
        paths,
        logger.clone(),
        Rc::clone(&locale),
    );
    let mut app_handler = ErgonkitHostHandler {
        shared: Rc::clone(&shared),
    };

    // 6. 进入纯事件驱动 Win32 托盘消息泵（空载 0% CPU）
    let shared_for_ready = Rc::clone(&shared);
    if let Err(e) = run_tray_host_loop(
        initial_paused,
        Rc::clone(&locale),
        move |ctx| {
            // 注入主线程同步控制句柄，供设置页即时验证/重绑全局热键与刷新托盘菜单文案
            shared_for_ready.borrow_mut().host_control = Some(ctx.control_handle());
            bind_configured_hotkeys(ctx, &shared_for_ready);
            shared_for_ready.borrow().sync_tray_groups();
            // 启动与托盘/热键注册完毕后，在无活跃可见窗时修剪初始化冷页，确保静默托盘态 Working Set 远低于 10 MB
            let _ = trim_working_set_if_idle();
        },
        &mut app_handler,
    ) {
        logger.log(
            LogLevel::Error,
            LogDomain::App,
            &format!("host_loop_failed err={e}"),
        );
    }

    // 7. 优雅退出收尾：记录最终资源指标，LoggerGuard Drop 自动冲刷并结束写盘线程
    let exit_health = sample_resource_health();
    logger.log(
        LogLevel::Info,
        LogDomain::App,
        &format!(
            "exiting working_set_kb={} gdi={} user={} handles={} dropped_logs={}",
            exit_health.working_set_kb,
            exit_health.gdi_objects,
            exit_health.user_objects,
            exit_health.handle_count,
            logger.dropped_count()
        ),
    );
    drop(logger_guard);
}

struct ErgonkitHostHandler {
    shared: Rc<RefCell<AppSharedState>>,
}

impl HostEventHandler for ErgonkitHostHandler {
    fn on_event(&mut self, ctx: &mut HostRuntimeContext, event: HostEvent) {
        match event {
            HostEvent::BeforeTrayMenuOpen => {
                let (active_pins, closed_pins, cap_lbl, quick_lbl, pin_lbl) = {
                    let st = self.shared.borrow();
                    let pm = st.screenshot.pin_manager().borrow();
                    (
                        pm.active_count(),
                        pm.closed_count(),
                        st.config.screenshot.capture_hotkey.display_label(),
                        st.config.screenshot.quick_capture_hotkey.display_label(),
                        st.config.screenshot.pin_hotkey.display_label(),
                    )
                };
                ctx.set_tray_pin_counts(active_pins, closed_pins);
                ctx.set_tray_hotkey_labels(cap_lbl, quick_lbl, pin_lbl);
                self.shared.borrow().sync_tray_groups();
            }
            HostEvent::TrayDoubleClick | HostEvent::ActivateExistingInstance => {
                open_or_activate_settings_window(&self.shared);
            }
            HostEvent::TrayCommand(cmd) => match cmd {
                TrayMenuCommand::ToggleGlobalPause => {
                    let next = !self.shared.borrow().config.general.global_paused;
                    self.shared.borrow_mut().set_global_paused(next);
                    ctx.set_tray_paused(next);
                }
                TrayMenuCommand::StartScreenshot => {
                    let (paused, snap, pin_hk, coord) = {
                        let st = self.shared.borrow();
                        (
                            st.config.general.global_paused,
                            st.config.screenshot.smart_window_snap,
                            st.config.screenshot.pin_hotkey,
                            Rc::clone(&st.screenshot),
                        )
                    };
                    if !paused {
                        coord.start_capture(CaptureMode::Normal, snap, pin_hk);
                    }
                }
                TrayMenuCommand::StartQuickScreenshot => {
                    let (paused, snap, pin_hk, coord) = {
                        let st = self.shared.borrow();
                        (
                            st.config.general.global_paused,
                            st.config.screenshot.smart_window_snap,
                            st.config.screenshot.pin_hotkey,
                            Rc::clone(&st.screenshot),
                        )
                    };
                    if !paused {
                        coord.start_capture(CaptureMode::Quick, snap, pin_hk);
                    }
                }
                TrayMenuCommand::PinFromClipboard => {
                    let (paused, coord) = {
                        let st = self.shared.borrow();
                        (
                            st.config.general.global_paused,
                            Rc::clone(&st.screenshot),
                        )
                    };
                    if !paused {
                        coord.trigger_pin_from_clipboard();
                    }
                }
                TrayMenuCommand::RestoreClosedPins => {
                    let pm = Rc::clone(self.shared.borrow().screenshot.pin_manager());
                    let _ = PinWindowManager::restore_closed_pins(&pm);
                }
                TrayMenuCommand::DestroyAllPins => {
                    let pm = Rc::clone(self.shared.borrow().screenshot.pin_manager());
                    pm.borrow_mut().destroy_all();
                }
                TrayMenuCommand::SelectGroup(idx) => {
                    let target_id = self
                        .shared
                        .borrow()
                        .group_store
                        .borrow()
                        .registry()
                        .groups()
                        .get(idx)
                        .map(|g| g.id.clone());
                    if let Some(gid) = target_id {
                        let _ = self.shared.borrow().switch_active_group(&gid);
                    }
                }
                TrayMenuCommand::OpenActiveGroupFolder => {
                    let dir = {
                        let st = self.shared.borrow();
                        let gs = st.group_store.borrow();
                        gs.group_dir(gs.active_group_id())
                    };
                    let _ = std::fs::create_dir_all(&dir);
                    let _ = open_in_explorer(&dir);
                }
                TrayMenuCommand::ClearActiveGroup => {
                    let gid = self
                        .shared
                        .borrow()
                        .group_store
                        .borrow()
                        .active_group_id()
                        .to_string();
                    let cleared = self
                        .shared
                        .borrow()
                        .group_store
                        .borrow_mut()
                        .clear_group(&gid);
                    if cleared > 0 {
                        let st = self.shared.borrow();
                        st.screenshot
                            .pin_manager()
                            .borrow_mut()
                            .close_gallery_for_group(&gid);
                        st.sync_tray_groups();
                        if let Some(ref win) = st.open_window {
                            win.request_repaint();
                        }
                    }
                }
                TrayMenuCommand::OpenSettings => {
                    open_or_activate_settings_window(&self.shared);
                }
                TrayMenuCommand::ExportDiagnostics => {
                    let _ = self.shared.borrow().export_diagnostics();
                }
                TrayMenuCommand::OpenLogsFolder => {
                    let logs_dir = self.shared.borrow().paths.logs_dir.clone();
                    let _ = open_in_explorer(&logs_dir);
                }
                TrayMenuCommand::ExitApp => {
                    let coord = Rc::clone(&self.shared.borrow().screenshot);
                    coord.shutdown_all();
                    if let Some(win) = self.shared.borrow().open_window.as_ref() {
                        win.close();
                    }
                    ctx.request_quit();
                }
            },
            HostEvent::HotkeyTriggered(action) => {
                let (paused, ss_enabled, smart_snap, pin_hk, coord, logger) = {
                    let st = self.shared.borrow();
                    (
                        st.config.general.global_paused,
                        st.config.screenshot.enabled,
                        st.config.screenshot.smart_window_snap,
                        st.config.screenshot.pin_hotkey,
                        Rc::clone(&st.screenshot),
                        st.logger.clone(),
                    )
                };
                if paused {
                    logger.log(
                        LogLevel::Debug,
                        LogDomain::App,
                        &format!("hotkey_ignored_global_paused action={}", action.log_key()),
                    );
                    return;
                }
                logger.log(
                    LogLevel::Info,
                    LogDomain::App,
                    &format!("hotkey_triggered action={}", action.log_key()),
                );
                match action {
                    HotkeyAction::ScreenshotCapture if ss_enabled => {
                        coord.start_capture(CaptureMode::Normal, smart_snap, pin_hk);
                    }
                    HotkeyAction::ScreenshotQuickCapture if ss_enabled => {
                        coord.start_capture(CaptureMode::Quick, smart_snap, pin_hk);
                    }
                    HotkeyAction::ScreenshotPin if ss_enabled => {
                        coord.trigger_pin_from_clipboard();
                    }
                    _ => {}
                }
            }
            HostEvent::DisplayTopologyChanged => {
                let monitors = enumerate_monitors();
                self.shared.borrow().logger.log(
                    LogLevel::Info,
                    LogDomain::App,
                    &format!("display_topology_changed monitors={}", monitors.len()),
                );
            }
            HostEvent::PowerResumed => {
                self.shared
                    .borrow()
                    .logger
                    .log(LogLevel::Info, LogDomain::App, "system_power_resumed");
            }
            HostEvent::SystemThemeChanged { is_dark } => {
                self.shared.borrow().logger.log(
                    LogLevel::Debug,
                    LogDomain::Ui,
                    &format!("system_theme_changed is_dark={is_dark}"),
                );
            }
        }

        // 同步托盘全局暂停与活跃/已关闭贴图计数
        let (current_paused, active_pins, closed_pins) = {
            let st = self.shared.borrow();
            let pm = st.screenshot.pin_manager().borrow();
            (
                st.config.general.global_paused,
                pm.active_count(),
                pm.closed_count(),
            )
        };
        ctx.set_tray_paused(current_paused);
        ctx.set_tray_pin_counts(active_pins, closed_pins);
        self.shared.borrow().sync_tray_groups();
    }
}

fn bind_configured_hotkeys(ctx: &mut HostRuntimeContext, shared: &Rc<RefCell<AppSharedState>>) {
    let (paused, cap_enabled, cap_hk, quick_hk, pin_hk, clk_enabled, clk_hk, logger) = {
        let st = shared.borrow();
        (
            st.config.general.global_paused,
            st.config.screenshot.enabled,
            st.config.screenshot.capture_hotkey,
            st.config.screenshot.quick_capture_hotkey,
            st.config.screenshot.pin_hotkey,
            st.config.clicker.enabled,
            st.config.clicker.toggle_hotkey,
            st.logger.clone(),
        )
    };

    ctx.set_tray_hotkey_labels(
        cap_hk.display_label(),
        quick_hk.display_label(),
        pin_hk.display_label(),
    );

    if paused {
        logger.log(
            LogLevel::Info,
            LogDomain::App,
            "hotkeys_skipped_global_paused",
        );
        return;
    }

    if cap_enabled {
        bind_and_log(ctx, HotkeyAction::ScreenshotCapture, cap_hk, &logger);
        bind_and_log(ctx, HotkeyAction::ScreenshotQuickCapture, quick_hk, &logger);
        bind_and_log(ctx, HotkeyAction::ScreenshotPin, pin_hk, &logger);
    }
    if clk_enabled {
        bind_and_log(ctx, HotkeyAction::ClickerToggle, clk_hk, &logger);
    }
}

fn bind_and_log(
    ctx: &mut HostRuntimeContext,
    action: HotkeyAction,
    spec: ergonkit_core::common::HotkeySpec,
    logger: &AsyncLogger,
) {
    match ctx.bind_hotkey(action, spec) {
        Ok(()) => logger.log(
            LogLevel::Info,
            LogDomain::App,
            &format!(
                "hotkey_bound action={} key={}",
                action.log_key(),
                spec.display_label()
            ),
        ),
        Err(e) => logger.log(
            LogLevel::Warn,
            LogDomain::App,
            &format!("hotkey_bind_failed action={} err={e}", action.log_key()),
        ),
    }
}

fn install_panic_hook(logger: Option<AsyncLogger>) {
    panic::set_hook(Box::new(move |info| {
        // 铁律：第一行必须先卸载全局低级钩子解锁鼠标，随后再落盘崩溃报告
        emergency_unhook_all();

        if let Some(ref log) = logger {
            let current = thread::current();
            let thread_name = current.name().unwrap_or("unnamed");
            let location = info
                .location()
                .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
                .unwrap_or_else(|| String::from("unknown"));
            let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = info.payload().downcast_ref::<String>() {
                s.clone()
            } else {
                String::from("non-string panic payload")
            };
            let _ = log.write_crash_report(thread_name, &location, &payload);
        }
    }));
}
