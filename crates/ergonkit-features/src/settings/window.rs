//! 按需创建与销毁的纯原生 Fluent 设置窗口与诊断面板
//!
//! @description 仅在用户打开设置时创建 HWND 与 Direct2D/DirectComposition 上下文；支持 5 栏导航、配置实时持久化、
//!              5 项实时健康卡片、日志级别热切换与一键导出诊断快照；关窗即释放渲染资源并执行句柄泄露核验
//! @author Ahxin
//! @date 2026-12-28

use std::cell::RefCell;
use std::rc::Rc;

use ergonkit_core::common::{
    AppConfig, AutostartMode, DipPoint, DipRect, HandleLeakDetector, HotkeySlot, HotkeySpec,
    LatencyHistogram, LogDomain, LogLevel, ResourceHealthSnapshot, WheelGestureAction,
};
use ergonkit_core::screenshot::CaptureMode;
use ergonkit_platform::diagnostics::{
    export_diagnostics_snapshot, sample_resource_health, AsyncLogger, DiagnosticsExportContext,
};
use ergonkit_platform::graphics::{Canvas2D, FontWeight, TextAlign, TextStyle};
use ergonkit_platform::win32::{
    create_fluent_window, is_current_process_elevated, open_in_explorer, query_windows_version,
    save_config, AppPaths, FluentWindowDelegate, FluentWindowHandle, HostControlHandle,
    HotkeyAction, KeyModifiers, SystemClock,
};
use ergonkit_ui::theme::FluentTheme;
use crate::screenshot::{PinWindowManager, ScreenshotCoordinator};
use ergonkit_ui::widgets::{
    draw_badge, draw_button, draw_hotkey_recorder, draw_metric_card, draw_nav_item,
    draw_page_header, draw_setting_card, draw_setting_card_with_reserve, draw_toggle_switch,
    hit_test, HitRegion,
};

/// 设置页左侧 5 栏导航枚举
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    General,
    Screenshot,
    Gesture,
    Clicker,
    Diagnostics,
}

impl SettingsTab {
    const ALL: [Self; 5] = [
        Self::General,
        Self::Screenshot,
        Self::Gesture,
        Self::Clicker,
        Self::Diagnostics,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::General => "常规",
            Self::Screenshot => "截图与贴图",
            Self::Gesture => "鼠标手势",
            Self::Clicker => "鼠标连点",
            Self::Diagnostics => "诊断与日志",
        }
    }
}

/// 主线程内共享的应用运行时状态（在托盘宿主与按需设置窗之间零锁同步）
///
/// @description 集中持有配置、日志器、路径、性能直方图、句柄泄露检测器与当前活跃设置窗句柄
/// @author Ahxin
/// @date 2026-12-28
pub struct AppSharedState {
    pub app_version: String,
    pub version_code: u32,
    pub os_version: String,
    pub is_elevated: bool,
    pub config: AppConfig,
    pub paths: AppPaths,
    pub logger: AsyncLogger,
    pub hook_histogram: LatencyHistogram,
    pub leak_detector: HandleLeakDetector,
    pub screenshot: Rc<ScreenshotCoordinator>,
    pub host_control: Option<HostControlHandle>,
    pub open_window: Option<FluentWindowHandle>,
    pub on_pause_changed: Option<Box<dyn FnMut(bool)>>,
}

fn slot_to_action(slot: HotkeySlot) -> HotkeyAction {
    match slot {
        HotkeySlot::ScreenshotCapture => HotkeyAction::ScreenshotCapture,
        HotkeySlot::ScreenshotQuickCapture => HotkeyAction::ScreenshotQuickCapture,
        HotkeySlot::ScreenshotPin => HotkeyAction::ScreenshotPin,
        HotkeySlot::ClickerToggle => HotkeyAction::ClickerToggle,
    }
}

impl AppSharedState {
    /// 将当前配置的全局热键与托盘快捷键文案即时同步至宿主窗口
    pub fn sync_hotkeys_and_tray(&self) {
        let Some(ref host) = self.host_control else {
            return;
        };
        host.set_tray_hotkey_labels(
            self.config.screenshot.capture_hotkey.display_label(),
            self.config.screenshot.quick_capture_hotkey.display_label(),
            self.config.screenshot.pin_hotkey.display_label(),
        );
        if self.config.screenshot.enabled {
            self.bind_and_log(
                host,
                HotkeyAction::ScreenshotCapture,
                self.config.screenshot.capture_hotkey,
            );
            self.bind_and_log(
                host,
                HotkeyAction::ScreenshotQuickCapture,
                self.config.screenshot.quick_capture_hotkey,
            );
            self.bind_and_log(
                host,
                HotkeyAction::ScreenshotPin,
                self.config.screenshot.pin_hotkey,
            );
        } else {
            host.unbind_hotkey(HotkeyAction::ScreenshotCapture);
            host.unbind_hotkey(HotkeyAction::ScreenshotQuickCapture);
            host.unbind_hotkey(HotkeyAction::ScreenshotPin);
        }
        if self.config.clicker.enabled {
            self.bind_and_log(
                host,
                HotkeyAction::ClickerToggle,
                self.config.clicker.toggle_hotkey,
            );
        } else {
            host.unbind_hotkey(HotkeyAction::ClickerToggle);
        }
    }

    fn bind_and_log(&self, host: &HostControlHandle, action: HotkeyAction, spec: HotkeySpec) {
        if let Err(e) = host.bind_hotkey(action, spec) {
            self.logger.log(
                LogLevel::Warn,
                LogDomain::App,
                &format!("hotkey_bind_failed action={} err={e}", action.log_key()),
            );
        }
    }

    /// 挂起全局热键（进入快捷键捕获录制态，防止录制已绑定热键时自触发）
    pub fn suspend_global_hotkeys(&self) {
        if let Some(ref host) = self.host_control {
            host.suspend_hotkeys();
        }
    }

    /// 恢复此前挂起的全局热键
    pub fn resume_global_hotkeys(&self) {
        if let Some(ref host) = self.host_control {
            for (action, err) in host.resume_hotkeys() {
                self.logger.log(
                    LogLevel::Warn,
                    LogDomain::App,
                    &format!("hotkey_resume_failed action={} err={err}", action.log_key()),
                );
            }
        }
    }

    /// 校验并原子保存指定槽位的新全局快捷键（含合法性校验、应用内冲突、系统占用探测与托盘同步）
    pub fn update_hotkey_slot(
        &mut self,
        slot: HotkeySlot,
        candidate: HotkeySpec,
    ) -> Result<String, String> {
        if let Err(msg) = candidate.validate_binding() {
            return Err(msg.to_string());
        }
        if let Some(other) = self.config.find_hotkey_conflict(slot, candidate) {
            return Err(format!(
                "快捷键 {} 与「{}」冲突，请更换其他组合",
                candidate.display_label(),
                other.label()
            ));
        }

        let action = slot_to_action(slot);
        let should_register = match slot {
            HotkeySlot::ScreenshotCapture
            | HotkeySlot::ScreenshotQuickCapture
            | HotkeySlot::ScreenshotPin => self.config.screenshot.enabled,
            HotkeySlot::ClickerToggle => self.config.clicker.enabled,
        };

        if should_register {
            if let Some(ref host) = self.host_control {
                if let Err(e) = host.probe_hotkey_available(action, candidate) {
                    return Err(format!(
                        "快捷键 {} 已被系统或其他程序占用，请更换组合 ({e})",
                        candidate.display_label()
                    ));
                }
            }
        }

        self.config.set_hotkey(slot, candidate);
        self.persist_config();

        if let Some(ref host) = self.host_control {
            if should_register {
                let _ = host.bind_hotkey(action, candidate);
            }
            let _ = host.resume_hotkeys();
            host.set_tray_hotkey_labels(
                self.config.screenshot.capture_hotkey.display_label(),
                self.config.screenshot.quick_capture_hotkey.display_label(),
                self.config.screenshot.pin_hotkey.display_label(),
            );
        }

        let label = candidate.display_label();
        self.logger.log(
            LogLevel::Info,
            LogDomain::Config,
            &format!("hotkey_updated action={} key={label}", action.log_key()),
        );
        Ok(format!("已保存「{}」快捷键：{label}", slot.label()))
    }
    /// 切换全局暂停状态并同步落盘、写日志与回调托盘刷新
    pub fn set_global_paused(&mut self, paused: bool) {
        if self.config.general.global_paused == paused {
            return;
        }
        self.config.general.global_paused = paused;
        self.persist_config();
        self.logger.log(
            LogLevel::Info,
            LogDomain::App,
            &format!("global_paused_changed paused={paused}"),
        );
        if let Some(cb) = self.on_pause_changed.as_mut() {
            cb(paused);
        }
        if let Some(win) = self.open_window.as_ref() {
            win.request_repaint();
        }
    }

    /// 热切换日志级别并持久化至配置文件
    pub fn set_log_level(&mut self, level: LogLevel) {
        self.config.logging.level = level;
        self.logger.set_level(level);
        self.persist_config();
        self.logger.log(
            LogLevel::Info,
            LogDomain::Config,
            &format!("log_level_changed level={}", level.as_str()),
        );
    }

    /// 原子保存当前配置并在失败时记录告警日志
    pub fn persist_config(&self) {
        if let Err(e) = save_config(&self.paths, &self.config) {
            self.logger.log(
                LogLevel::Warn,
                LogDomain::Config,
                &format!("save_config_failed err={e}"),
            );
        }
    }

    /// 导出三维度全量诊断快照，返回导出路径文本
    pub fn export_diagnostics(&self) -> Result<String, String> {
        let ctx = DiagnosticsExportContext {
            app_version: &self.app_version,
            version_code: self.version_code,
            global_paused: self.config.general.global_paused,
            paths: &self.paths,
            logger: &self.logger,
            hook_stats: self.hook_histogram.snapshot(),
        };
        export_diagnostics_snapshot(&ctx)
            .map(|p| p.display().to_string())
            .map_err(|e| e.to_string())
    }
}

/// 打开或激活按需原生设置窗口
///
/// @description 若窗口已存在直接前置激活；否则按需创建并记录打开耗时与内存基线至 [UI] 日志
/// @author Ahxin
/// @date 2026-12-28
pub fn open_or_activate_settings_window(shared: &Rc<RefCell<AppSharedState>>) {
    {
        let state = shared.borrow();
        if let Some(existing) = state.open_window.as_ref() {
            existing.activate();
            return;
        }
    }

    let clock = SystemClock::new();
    let start_qpc = clock.qpc_now();
    let before_health = sample_resource_health();

    let delegate = Box::new(SettingsWindowView::new(Rc::clone(shared), before_health));
    match create_fluent_window("Ergonkit 设置", 860.0, 580.0, Some(2000), delegate) {
        Ok(handle) => {
            let elapsed_us = clock.elapsed_us(start_qpc, clock.qpc_now());
            let open_ms = elapsed_us as f64 / 1000.0;
            let after_health = sample_resource_health();
            let mut state = shared.borrow_mut();
            let level = if open_ms > 50.0 {
                LogLevel::Warn
            } else {
                LogLevel::Info
            };
            state.logger.log(
                level,
                LogDomain::Ui,
                &format!(
                    "settings_opened open_ms={open_ms:.2} working_set_kb={} gdi={} user={}",
                    after_health.working_set_kb, after_health.gdi_objects, after_health.user_objects
                ),
            );
            state.open_window = Some(handle);
        }
        Err(e) => {
            shared.borrow().logger.log(
                LogLevel::Error,
                LogDomain::Ui,
                &format!("settings_open_failed err={e}"),
            );
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ControlId {
    Tab(SettingsTab),
    ToggleGlobalPause,
    CycleAutostart,
    OpenDataDir,
    ToggleScreenshotEnabled,
    ToggleSmartSnap,
    RecordHotkey(HotkeySlot),
    TriggerCaptureNow,
    TriggerQuickCaptureNow,
    TriggerPinClipboard,
    ToggleGestureEnabled,
    ToggleGestureTrail,
    CycleWheelAction,
    DeadzoneMinus,
    DeadzonePlus,
    ToggleClickerEnabled,
    ToggleClickerMiniBar,
    SetLogLevel(LogLevel),
    ExportDiagnostics,
    OpenLogsDir,
}

struct SettingsWindowView {
    shared: Rc<RefCell<AppSharedState>>,
    active_tab: SettingsTab,
    hovered: Option<ControlId>,
    hits: Vec<HitRegion<ControlId>>,
    cached_health: ResourceHealthSnapshot,
    before_open_health: ResourceHealthSnapshot,
    status_banner: Option<String>,
    recording_hotkey: Option<HotkeySlot>,
    scroll_y: f32,
}

impl SettingsWindowView {
    fn new(shared: Rc<RefCell<AppSharedState>>, before_open_health: ResourceHealthSnapshot) -> Self {
        Self {
            shared,
            active_tab: SettingsTab::General,
            hovered: None,
            hits: Vec::with_capacity(32),
            cached_health: sample_resource_health(),
            before_open_health,
            status_banner: None,
            recording_hotkey: None,
            scroll_y: 0.0,
        }
    }

    fn cancel_hotkey_recording(&mut self) -> bool {
        if self.recording_hotkey.take().is_some() {
            self.shared.borrow().resume_global_hotkeys();
            true
        } else {
            false
        }
    }

    fn handle_click(&mut self, id: ControlId) {
        // 点击任何非当前录制框控件时先结束录制并恢复全局热键
        if !matches!(id, ControlId::RecordHotkey(_)) {
            self.cancel_hotkey_recording();
        }

        match id {
            ControlId::Tab(tab) => {
                self.active_tab = tab;
                self.scroll_y = 0.0;
                self.status_banner = None;
                if tab == SettingsTab::Diagnostics {
                    self.cached_health = sample_resource_health();
                }
            }
            ControlId::ToggleGlobalPause => {
                let next = !self.shared.borrow().config.general.global_paused;
                self.shared.borrow_mut().set_global_paused(next);
            }
            ControlId::CycleAutostart => {
                let mut st = self.shared.borrow_mut();
                st.config.general.autostart = match st.config.general.autostart {
                    AutostartMode::Disabled => AutostartMode::StandardUser,
                    AutostartMode::StandardUser => AutostartMode::ElevatedTask,
                    AutostartMode::ElevatedTask => AutostartMode::Disabled,
                };
                st.persist_config();
            }
            ControlId::OpenDataDir => {
                let dir = self.shared.borrow().paths.data_dir.clone();
                if let Err(e) = open_in_explorer(&dir) {
                    self.status_banner = Some(format!("打开数据目录失败：{e}"));
                }
            }
            ControlId::ToggleScreenshotEnabled => {
                let mut st = self.shared.borrow_mut();
                st.config.screenshot.enabled = !st.config.screenshot.enabled;
                st.persist_config();
                st.sync_hotkeys_and_tray();
            }
            ControlId::ToggleSmartSnap => {
                let mut st = self.shared.borrow_mut();
                st.config.screenshot.smart_window_snap = !st.config.screenshot.smart_window_snap;
                st.persist_config();
            }
            ControlId::RecordHotkey(slot) => {
                if self.recording_hotkey == Some(slot) {
                    self.cancel_hotkey_recording();
                    self.status_banner = Some(String::from("已取消快捷键录制"));
                } else {
                    self.recording_hotkey = Some(slot);
                    self.shared.borrow().suspend_global_hotkeys();
                    self.status_banner = Some(format!(
                        "请按下「{}」的新快捷键，按 Esc 取消",
                        slot.label()
                    ));
                }
            }
            ControlId::TriggerCaptureNow => {
                let (snap, pin_hk, coord) = {
                    let st = self.shared.borrow();
                    (
                        st.config.screenshot.smart_window_snap,
                        st.config.screenshot.pin_hotkey,
                        Rc::clone(&st.screenshot),
                    )
                };
                coord.start_capture(CaptureMode::Normal, snap, pin_hk);
            }
            ControlId::TriggerQuickCaptureNow => {
                let (snap, pin_hk, coord) = {
                    let st = self.shared.borrow();
                    (
                        st.config.screenshot.smart_window_snap,
                        st.config.screenshot.pin_hotkey,
                        Rc::clone(&st.screenshot),
                    )
                };
                coord.start_capture(CaptureMode::Quick, snap, pin_hk);
            }
            ControlId::TriggerPinClipboard => {
                let coord = Rc::clone(&self.shared.borrow().screenshot);
                coord.trigger_pin_from_clipboard();
            }
            ControlId::ToggleGestureEnabled => {
                let mut st = self.shared.borrow_mut();
                st.config.gesture.enabled = !st.config.gesture.enabled;
                st.persist_config();
            }
            ControlId::ToggleGestureTrail => {
                let mut st = self.shared.borrow_mut();
                st.config.gesture.show_trail_hud = !st.config.gesture.show_trail_hud;
                st.persist_config();
            }
            ControlId::CycleWheelAction => {
                let mut st = self.shared.borrow_mut();
                st.config.gesture.right_wheel_action = match st.config.gesture.right_wheel_action {
                    WheelGestureAction::SwitchTabs => WheelGestureAction::VolumeControl,
                    WheelGestureAction::VolumeControl => WheelGestureAction::Disabled,
                    WheelGestureAction::Disabled => WheelGestureAction::SwitchTabs,
                };
                st.persist_config();
            }
            ControlId::DeadzoneMinus => {
                let mut st = self.shared.borrow_mut();
                st.config.gesture.deadzone_px = st.config.gesture.deadzone_px.saturating_sub(2).max(4);
                st.persist_config();
            }
            ControlId::DeadzonePlus => {
                let mut st = self.shared.borrow_mut();
                st.config.gesture.deadzone_px = (st.config.gesture.deadzone_px + 2).min(48);
                st.persist_config();
            }
            ControlId::ToggleClickerEnabled => {
                let mut st = self.shared.borrow_mut();
                st.config.clicker.enabled = !st.config.clicker.enabled;
                st.persist_config();
            }
            ControlId::ToggleClickerMiniBar => {
                let mut st = self.shared.borrow_mut();
                st.config.clicker.show_runtime_mini_bar = !st.config.clicker.show_runtime_mini_bar;
                st.persist_config();
            }
            ControlId::SetLogLevel(level) => {
                self.shared.borrow_mut().set_log_level(level);
                self.status_banner = Some(format!("日志级别已热切换为 {}", level.as_str()));
            }
            ControlId::ExportDiagnostics => {
                let res = self.shared.borrow().export_diagnostics();
                self.status_banner = Some(match res {
                    Ok(path) => format!("诊断快照已导出：{path}"),
                    Err(e) => format!("导出诊断快照失败：{e}"),
                });
            }
            ControlId::OpenLogsDir => {
                let dir = self.shared.borrow().paths.logs_dir.clone();
                if let Err(e) = open_in_explorer(&dir) {
                    self.status_banner = Some(format!("打开日志目录失败：{e}"));
                }
            }
        }
    }

    fn paint_sidebar(&mut self, canvas: &mut dyn Canvas2D, theme: &FluentTheme, height: f32) {
        let sidebar_w = 196.0;
        let sidebar_rect = DipRect::from_xywh(0.0, 0.0, sidebar_w, height);
        canvas.fill_rounded_rect(sidebar_rect, 0.0, theme.sidebar_bg);
        canvas.draw_line(sidebar_w, 0.0, sidebar_w, height, theme.divider, 1.0);

        let brand_rect = DipRect::from_xywh(18.0, 18.0, sidebar_w - 36.0, 26.0);
        canvas.draw_text(
            "Ergonkit",
            brand_rect,
            TextStyle {
                size_dip: 17.0,
                weight: FontWeight::Bold,
                align: TextAlign::Leading,
                vcenter: true,
                wrap: false,
                color: theme.text_primary,
            },
        );

        let ver_text = {
            let st = self.shared.borrow();
            format!("v{}", st.app_version)
        };
        let ver_rect = DipRect::from_xywh(18.0, 42.0, sidebar_w - 36.0, 18.0);
        canvas.draw_text(
            &ver_text,
            ver_rect,
            TextStyle {
                size_dip: 11.5,
                weight: FontWeight::Regular,
                align: TextAlign::Leading,
                vcenter: true,
                wrap: false,
                color: theme.text_secondary,
            },
        );

        let mut y = 78.0;
        for tab in SettingsTab::ALL {
            let item_rect = DipRect::from_xywh(10.0, y, sidebar_w - 20.0, 36.0);
            let id = ControlId::Tab(tab);
            draw_nav_item(
                canvas,
                theme,
                item_rect,
                tab.label(),
                self.active_tab == tab,
                self.hovered == Some(id),
            );
            self.hits.push(HitRegion::new(id, item_rect));
            y += 42.0;
        }
    }

    fn paint_content(
        &mut self,
        canvas: &mut dyn Canvas2D,
        theme: &FluentTheme,
        width: f32,
        height: f32,
    ) {
        let content_x = 196.0;
        let content_w = (width - content_x).max(320.0);
        canvas.fill_rounded_rect(
            DipRect::from_xywh(content_x, 0.0, content_w, height),
            0.0,
            theme.content_bg,
        );

        let pad = 26.0;
        let card_x = content_x + pad;
        let card_w = (content_w - pad * 2.0).max(280.0);
        let y0 = 20.0 - self.scroll_y;

        match self.active_tab {
            SettingsTab::General => self.paint_general_tab(canvas, theme, card_x, y0, card_w),
            SettingsTab::Screenshot => self.paint_screenshot_tab(canvas, theme, card_x, y0, card_w),
            SettingsTab::Gesture => self.paint_gesture_tab(canvas, theme, card_x, y0, card_w),
            SettingsTab::Clicker => self.paint_clicker_tab(canvas, theme, card_x, y0, card_w),
            SettingsTab::Diagnostics => self.paint_diagnostics_tab(canvas, theme, card_x, y0, card_w),
        }
    }

    fn paint_general_tab(
        &mut self,
        canvas: &mut dyn Canvas2D,
        theme: &FluentTheme,
        x: f32,
        y: f32,
        w: f32,
    ) {
        draw_page_header(
            canvas,
            theme,
            DipRect::from_xywh(x, y, w, 56.0),
            "常规",
            "启动、全局暂停与本地数据目录设置",
        );

        let (paused, autostart, data_dir_str, is_portable, version_line, os_line) = {
            let st = self.shared.borrow();
            (
                st.config.general.global_paused,
                st.config.general.autostart,
                st.paths.data_dir.display().to_string(),
                st.paths.is_portable,
                format!("关于 Ergonkit  v{}", st.app_version),
                st.os_version.clone(),
            )
        };

        let mut cy = y + 72.0;

        // 1. 全局暂停卡片
        let c1 = DipRect::from_xywh(x, cy, w, 68.0);
        draw_setting_card(
            canvas,
            theme,
            c1,
            "全局暂停",
            "临时挂起鼠标手势与连点功能，适合游戏或全屏演示",
        );
        let sw1 = DipRect::from_xywh(c1.right - 58.0, c1.top + 23.0, 42.0, 22.0);
        draw_toggle_switch(
            canvas,
            theme,
            sw1,
            paused,
            self.hovered == Some(ControlId::ToggleGlobalPause),
        );
        self.hits.push(HitRegion::new(ControlId::ToggleGlobalPause, sw1));
        cy += 80.0;

        // 2. 开机自动启动卡片
        let c2 = DipRect::from_xywh(x, cy, w, 68.0);
        draw_setting_card(
            canvas,
            theme,
            c2,
            "开机自动启动",
            "选择随系统启动时的权限方式（如需操作管理员窗口可切换管理员启动）",
        );
        let auto_label = match autostart {
            AutostartMode::Disabled => "关闭",
            AutostartMode::StandardUser => "普通启动",
            AutostartMode::ElevatedTask => "管理员启动",
        };
        let btn_auto = DipRect::from_xywh(c2.right - 134.0, c2.top + 19.0, 118.0, 30.0);
        draw_button(
            canvas,
            theme,
            btn_auto,
            auto_label,
            false,
            self.hovered == Some(ControlId::CycleAutostart),
        );
        self.hits.push(HitRegion::new(ControlId::CycleAutostart, btn_auto));
        cy += 80.0;

        // 3. 数据目录卡片
        let c3 = DipRect::from_xywh(x, cy, w, 72.0);
        let dir_desc = format!(
            "{} · {}",
            if is_portable { "便携目录" } else { "标准目录" },
            data_dir_str
        );
        draw_setting_card(canvas, theme, c3, "数据目录", &dir_desc);
        let btn_dir = DipRect::from_xywh(c3.right - 116.0, c3.top + 21.0, 100.0, 30.0);
        draw_button(
            canvas,
            theme,
            btn_dir,
            "打开目录",
            false,
            self.hovered == Some(ControlId::OpenDataDir),
        );
        self.hits.push(HitRegion::new(ControlId::OpenDataDir, btn_dir));
        cy += 84.0;

        // 4. 关于卡片（去噪：仅呈现简洁版本与系统环境）
        let c4 = DipRect::from_xywh(x, cy, w, 68.0);
        draw_setting_card_with_reserve(canvas, theme, c4, &version_line, &os_line, 24.0);
    }

    fn paint_screenshot_tab(
        &mut self,
        canvas: &mut dyn Canvas2D,
        theme: &FluentTheme,
        x: f32,
        y: f32,
        w: f32,
    ) {
        draw_page_header(
            canvas,
            theme,
            DipRect::from_xywh(x, y, w, 56.0),
            "截图与贴图",
            "截图模式、智能吸附与全局快捷键设置",
        );

        let (enabled, smart_snap, cap_hk, quick_hk, pin_hk, active_pins, closed_pins) = {
            let st = self.shared.borrow();
            let pm = st.screenshot.pin_manager().borrow();
            (
                st.config.screenshot.enabled,
                st.config.screenshot.smart_window_snap,
                st.config.screenshot.capture_hotkey.display_label(),
                st.config.screenshot.quick_capture_hotkey.display_label(),
                st.config.screenshot.pin_hotkey.display_label(),
                pm.active_count(),
                pm.closed_count(),
            )
        };

        let mut cy = y + 66.0;
        let c1 = DipRect::from_xywh(x, cy, w, 64.0);
        draw_setting_card(
            canvas,
            theme,
            c1,
            "启用截图与贴图",
            "开启后可通过下方快捷键触发截图与桌面贴图",
        );
        let sw1 = DipRect::from_xywh(c1.right - 58.0, c1.top + 21.0, 42.0, 22.0);
        draw_toggle_switch(
            canvas,
            theme,
            sw1,
            enabled,
            self.hovered == Some(ControlId::ToggleScreenshotEnabled),
        );
        self.hits
            .push(HitRegion::new(ControlId::ToggleScreenshotEnabled, sw1));
        cy += 74.0;

        let c2 = DipRect::from_xywh(x, cy, w, 64.0);
        draw_setting_card(
            canvas,
            theme,
            c2,
            "自动识别窗口与界面元素",
            "截图时移动鼠标可自动吸附窗口与控件边缘",
        );
        let sw2 = DipRect::from_xywh(c2.right - 58.0, c2.top + 21.0, 42.0, 22.0);
        draw_toggle_switch(
            canvas,
            theme,
            sw2,
            smart_snap,
            self.hovered == Some(ControlId::ToggleSmartSnap),
        );
        self.hits.push(HitRegion::new(ControlId::ToggleSmartSnap, sw2));
        cy += 74.0;

        // 3. 可自定义快捷键分组卡片（普通截图 / 快速截图 / 贴图）
        let hk_card_h = 158.0;
        let c3 = DipRect::from_xywh(x, cy, w, hk_card_h);
        canvas.fill_rounded_rect(c3, 8.0, theme.card_bg);
        canvas.stroke_rounded_rect(c3, 8.0, theme.card_border, 1.0);

        let hk_rows: [(HotkeySlot, &str, &str, &str); 3] = [
            (
                HotkeySlot::ScreenshotCapture,
                "普通截图",
                "框选后支持标注、保存或贴图",
                &cap_hk,
            ),
            (
                HotkeySlot::ScreenshotQuickCapture,
                "快速截图",
                "框选松手后立即复制到剪贴板",
                &quick_hk,
            ),
            (
                HotkeySlot::ScreenshotPin,
                "桌面贴图",
                "将剪贴板图片置顶贴在桌面上",
                &pin_hk,
            ),
        ];

        let recorder_w = 166.0;
        let row_h = 46.0;
        for (idx, (slot, title, desc, label)) in hk_rows.iter().enumerate() {
            let ry = c3.top + 10.0 + (idx as f32) * row_h;
            if idx > 0 {
                canvas.draw_line(
                    c3.left + 16.0,
                    ry - 2.0,
                    c3.right - 16.0,
                    ry - 2.0,
                    theme.divider,
                    1.0,
                );
            }
            let text_right = (c3.right - recorder_w - 28.0).max(c3.left + 120.0);
            canvas.draw_text(
                title,
                DipRect::new(c3.left + 16.0, ry + 2.0, text_right, ry + 21.0),
                TextStyle {
                    size_dip: 13.5,
                    weight: FontWeight::SemiBold,
                    align: TextAlign::Leading,
                    vcenter: true,
                    wrap: false,
                    color: theme.text_primary,
                },
            );
            canvas.draw_text(
                desc,
                DipRect::new(c3.left + 16.0, ry + 22.0, text_right, ry + 40.0),
                TextStyle {
                    size_dip: 11.5,
                    weight: FontWeight::Regular,
                    align: TextAlign::Leading,
                    vcenter: true,
                    wrap: false,
                    color: theme.text_secondary,
                },
            );

            let rec_rect = DipRect::from_xywh(c3.right - recorder_w - 16.0, ry + 8.0, recorder_w, 28.0);
            let cid = ControlId::RecordHotkey(*slot);
            draw_hotkey_recorder(
                canvas,
                theme,
                rec_rect,
                label,
                self.recording_hotkey == Some(*slot),
                self.hovered == Some(cid),
            );
            self.hits.push(HitRegion::new(cid, rec_rect));
        }
        cy += hk_card_h + 10.0;

        // 4. 快捷操作卡片
        let c4 = DipRect::from_xywh(x, cy, w, 68.0);
        let pin_desc = if closed_pins > 0 {
            format!("当前贴图 {active_pins} 张，已关闭可恢复 {closed_pins} 张")
        } else {
            format!("当前活跃贴图 {active_pins} 张")
        };
        draw_setting_card_with_reserve(canvas, theme, c4, "快捷操作", &pin_desc, 306.0);
        let btn_cap = DipRect::from_xywh(c4.right - 294.0, c4.top + 19.0, 88.0, 30.0);
        let btn_quick = DipRect::from_xywh(c4.right - 198.0, c4.top + 19.0, 88.0, 30.0);
        let btn_pin = DipRect::from_xywh(c4.right - 102.0, c4.top + 19.0, 86.0, 30.0);
        draw_button(
            canvas,
            theme,
            btn_cap,
            "普通截图",
            true,
            self.hovered == Some(ControlId::TriggerCaptureNow),
        );
        draw_button(
            canvas,
            theme,
            btn_quick,
            "快速截图",
            false,
            self.hovered == Some(ControlId::TriggerQuickCaptureNow),
        );
        draw_button(
            canvas,
            theme,
            btn_pin,
            "剪贴板贴图",
            false,
            self.hovered == Some(ControlId::TriggerPinClipboard),
        );
        self.hits
            .push(HitRegion::new(ControlId::TriggerCaptureNow, btn_cap));
        self.hits
            .push(HitRegion::new(ControlId::TriggerQuickCaptureNow, btn_quick));
        self.hits
            .push(HitRegion::new(ControlId::TriggerPinClipboard, btn_pin));
        cy += 78.0;

        if let Some(banner) = self.status_banner.as_deref() {
            let banner_rect = DipRect::from_xywh(x, cy, w, 30.0);
            canvas.fill_rounded_rect(banner_rect, 6.0, theme.badge_bg);
            canvas.draw_text(
                banner,
                banner_rect.inset(12.0, 0.0),
                TextStyle {
                    size_dip: 12.0,
                    weight: FontWeight::Regular,
                    align: TextAlign::Leading,
                    vcenter: true,
                    wrap: false,
                    color: theme.text_primary,
                },
            );
        }
    }

    fn paint_gesture_tab(
        &mut self,
        canvas: &mut dyn Canvas2D,
        theme: &FluentTheme,
        x: f32,
        y: f32,
        w: f32,
    ) {
        draw_page_header(
            canvas,
            theme,
            DipRect::from_xywh(x, y, w, 56.0),
            "鼠标手势",
            "右键手势与滚轮快捷操作（计划于 v2.0.0 正式上线）",
        );

        let (enabled, trail, deadzone, wheel_action) = {
            let st = self.shared.borrow();
            (
                st.config.gesture.enabled,
                st.config.gesture.show_trail_hud,
                st.config.gesture.deadzone_px,
                st.config.gesture.right_wheel_action,
            )
        };

        let mut cy = y + 72.0;
        let c1 = DipRect::from_xywh(x, cy, w, 68.0);
        draw_setting_card(
            canvas,
            theme,
            c1,
            "启用鼠标手势",
            "按住右键滑动执行动作，短按不影响原生右键菜单",
        );
        let sw1 = DipRect::from_xywh(c1.right - 58.0, c1.top + 23.0, 42.0, 22.0);
        draw_toggle_switch(
            canvas,
            theme,
            sw1,
            enabled,
            self.hovered == Some(ControlId::ToggleGestureEnabled),
        );
        self.hits
            .push(HitRegion::new(ControlId::ToggleGestureEnabled, sw1));
        cy += 80.0;

        let c2 = DipRect::from_xywh(x, cy, w, 68.0);
        draw_setting_card(
            canvas,
            theme,
            c2,
            "右键滚轮扩展",
            "按住右键滚动滚轮，快速切换标签页或调节系统音量",
        );
        let wheel_label = match wheel_action {
            WheelGestureAction::SwitchTabs => "切换标签页",
            WheelGestureAction::VolumeControl => "调节系统音量",
            WheelGestureAction::Disabled => "已关闭",
        };
        let btn_wheel = DipRect::from_xywh(c2.right - 134.0, c2.top + 19.0, 118.0, 30.0);
        draw_button(
            canvas,
            theme,
            btn_wheel,
            wheel_label,
            false,
            self.hovered == Some(ControlId::CycleWheelAction),
        );
        self.hits
            .push(HitRegion::new(ControlId::CycleWheelAction, btn_wheel));
        cy += 80.0;

        let c3 = DipRect::from_xywh(x, cy, w, 68.0);
        draw_setting_card(
            canvas,
            theme,
            c3,
            "触发灵敏度（死区）",
            "移动超过该距离后开始识别手势（4 – 48 px）",
        );
        let b_minus = DipRect::from_xywh(c3.right - 134.0, c3.top + 20.0, 28.0, 28.0);
        let b_val = DipRect::from_xywh(c3.right - 100.0, c3.top + 20.0, 52.0, 28.0);
        let b_plus = DipRect::from_xywh(c3.right - 42.0, c3.top + 20.0, 28.0, 28.0);
        draw_button(
            canvas,
            theme,
            b_minus,
            "-",
            false,
            self.hovered == Some(ControlId::DeadzoneMinus),
        );
        draw_badge(canvas, theme, b_val, &format!("{deadzone} px"), true);
        draw_button(
            canvas,
            theme,
            b_plus,
            "+",
            false,
            self.hovered == Some(ControlId::DeadzonePlus),
        );
        self.hits.push(HitRegion::new(ControlId::DeadzoneMinus, b_minus));
        self.hits.push(HitRegion::new(ControlId::DeadzonePlus, b_plus));
        cy += 80.0;

        let c4 = DipRect::from_xywh(x, cy, w, 68.0);
        draw_setting_card(
            canvas,
            theme,
            c4,
            "显示手势轨迹与动作提示",
            "滑动时在屏幕上绘制轨迹并提示对应的动作名称",
        );
        let sw4 = DipRect::from_xywh(c4.right - 58.0, c4.top + 23.0, 42.0, 22.0);
        draw_toggle_switch(
            canvas,
            theme,
            sw4,
            trail,
            self.hovered == Some(ControlId::ToggleGestureTrail),
        );
        self.hits
            .push(HitRegion::new(ControlId::ToggleGestureTrail, sw4));
    }

    fn paint_clicker_tab(
        &mut self,
        canvas: &mut dyn Canvas2D,
        theme: &FluentTheme,
        x: f32,
        y: f32,
        w: f32,
    ) {
        draw_page_header(
            canvas,
            theme,
            DipRect::from_xywh(x, y, w, 56.0),
            "鼠标连点",
            "定时连点与急停设置（计划于 v3.0.0 正式上线）",
        );

        let (enabled, mini_bar, interval_ms, hk) = {
            let st = self.shared.borrow();
            (
                st.config.clicker.enabled,
                st.config.clicker.show_runtime_mini_bar,
                st.config.clicker.interval_ms,
                st.config.clicker.toggle_hotkey.display_label(),
            )
        };

        let mut cy = y + 72.0;
        let c1 = DipRect::from_xywh(x, cy, w, 68.0);
        draw_setting_card(
            canvas,
            theme,
            c1,
            "启用鼠标连点",
            "支持定时连续点击，内置 10 ms 最小安全间隔保护",
        );
        let sw1 = DipRect::from_xywh(c1.right - 58.0, c1.top + 23.0, 42.0, 22.0);
        draw_toggle_switch(
            canvas,
            theme,
            sw1,
            enabled,
            self.hovered == Some(ControlId::ToggleClickerEnabled),
        );
        self.hits
            .push(HitRegion::new(ControlId::ToggleClickerEnabled, sw1));
        cy += 80.0;

        let c2 = DipRect::from_xywh(x, cy, w, 68.0);
        draw_setting_card(
            canvas,
            theme,
            c2,
            "运行时显示悬浮状态条",
            "连点期间显示计数与停止按钮，停止后自动隐藏",
        );
        let sw2 = DipRect::from_xywh(c2.right - 58.0, c2.top + 23.0, 42.0, 22.0);
        draw_toggle_switch(
            canvas,
            theme,
            sw2,
            mini_bar,
            self.hovered == Some(ControlId::ToggleClickerMiniBar),
        );
        self.hits
            .push(HitRegion::new(ControlId::ToggleClickerMiniBar, sw2));
        cy += 80.0;

        let c3 = DipRect::from_xywh(x, cy, w, 72.0);
        draw_setting_card_with_reserve(
            canvas,
            theme,
            c3,
            "启停热键与默认间隔",
            "运行期间按热键或 Esc 可立即急停",
            184.0,
        );
        draw_badge(
            canvas,
            theme,
            DipRect::from_xywh(c3.right - 168.0, c3.top + 21.0, 72.0, 26.0),
            &format!("{hk} / ESC"),
            true,
        );
        draw_badge(
            canvas,
            theme,
            DipRect::from_xywh(c3.right - 90.0, c3.top + 21.0, 74.0, 26.0),
            &format!("{interval_ms} ms"),
            false,
        );
    }

    fn paint_diagnostics_tab(
        &mut self,
        canvas: &mut dyn Canvas2D,
        theme: &FluentTheme,
        x: f32,
        y: f32,
        w: f32,
    ) {
        draw_page_header(
            canvas,
            theme,
            DipRect::from_xywh(x, y, w, 56.0),
            "诊断与日志",
            "实时运行指标监控、日志级别切换与诊断报告导出",
        );

        let (active_level, dropped, is_elevated, hook_stats, build_label) = {
            let st = self.shared.borrow();
            (
                st.logger.level(),
                st.logger.dropped_count(),
                st.is_elevated,
                st.hook_histogram.snapshot(),
                format!("v{} (build {})", st.app_version, st.version_code),
            )
        };
        let health = self.cached_health;
        let pws_mb = health.private_working_set_mb();
        let total_ws_mb = health.working_set_mb();
        let ws_color = if pws_mb < 16.0 {
            theme.status_ok
        } else if pws_mb < 25.0 {
            theme.status_warn
        } else {
            theme.status_error
        };
        let hook_color = if hook_stats.p99_us <= 200 {
            theme.status_ok
        } else if hook_stats.p99_us <= 500 {
            theme.status_warn
        } else {
            theme.status_error
        };

        let gap = 12.0;
        let col3_w = (w - gap * 2.0) / 3.0;
        let row1_y = y + 70.0;
        let card_h = 88.0;

        // 第一行：内存与钩子延迟核心调试指标
        draw_metric_card(
            canvas,
            theme,
            DipRect::from_xywh(x, row1_y, col3_w, card_h),
            "专用内存 (工作集)",
            &format!("{pws_mb:.2} MB"),
            &format!("总工作集 {total_ws_mb:.1} MB"),
            ws_color,
        );
        draw_metric_card(
            canvas,
            theme,
            DipRect::from_xywh(x + col3_w + gap, row1_y, col3_w, card_h),
            "私有提交内存",
            &format!("{:.2} MB", health.private_bytes_mb()),
            &format!("{} KB", health.private_bytes_kb),
            theme.accent,
        );
        let hook_val = if hook_stats.samples == 0 {
            String::from("0 µs")
        } else {
            format!("{} µs", hook_stats.p99_us)
        };
        let hook_sub = if hook_stats.samples == 0 {
            String::from("待命")
        } else {
            format!("样本 {} · >500µs: {}", hook_stats.samples, hook_stats.slow_events_over_500us)
        };
        draw_metric_card(
            canvas,
            theme,
            DipRect::from_xywh(x + (col3_w + gap) * 2.0, row1_y, col3_w, card_h),
            "Hook P99 延迟",
            &hook_val,
            &hook_sub,
            hook_color,
        );

        // 第二行：句柄泄露监控与进程权限/构建版本
        let col2_w = (w - gap) / 2.0;
        let row2_y = row1_y + card_h + gap;
        draw_metric_card(
            canvas,
            theme,
            DipRect::from_xywh(x, row2_y, col2_w, card_h),
            "GDI / USER 句柄",
            &format!("{} / {}", health.gdi_objects, health.user_objects),
            &format!("总内核句柄 {}", health.handle_count),
            theme.status_ok,
        );
        draw_metric_card(
            canvas,
            theme,
            DipRect::from_xywh(x + col2_w + gap, row2_y, col2_w, card_h),
            "进程权限与构建",
            if is_elevated { "管理员 (High IL)" } else { "标准用户 (Medium IL)" },
            &build_label,
            if is_elevated {
                theme.status_ok
            } else {
                theme.accent
            },
        );

        // 第三行：日志级别切换
        let row3_y = row2_y + card_h + 16.0;
        let log_card = DipRect::from_xywh(x, row3_y, w, 68.0);
        draw_setting_card_with_reserve(
            canvas,
            theme,
            log_card,
            "日志级别",
            &format!("5 MB × 5 轮转 · 已丢弃低级日志 {dropped} 条"),
            236.0,
        );
        let levels = [LogLevel::Info, LogLevel::Debug, LogLevel::Trace];
        let seg_w = 64.0;
        let start_x = log_card.right - 16.0 - (seg_w * 3.0 + 12.0);
        for (i, lvl) in levels.iter().enumerate() {
            let rect = DipRect::from_xywh(
                start_x + (i as f32) * (seg_w + 6.0),
                log_card.top + 19.0,
                seg_w,
                30.0,
            );
            let cid = ControlId::SetLogLevel(*lvl);
            draw_button(
                canvas,
                theme,
                rect,
                lvl.as_str(),
                active_level == *lvl,
                self.hovered == Some(cid),
            );
            self.hits.push(HitRegion::new(cid, rect));
        }

        // 第四行：诊断报告与日志目录
        let row4_y = row3_y + 80.0;
        let act_card = DipRect::from_xywh(x, row4_y, w, 72.0);
        draw_setting_card_with_reserve(
            canvas,
            theme,
            act_card,
            "诊断报告与日志",
            "导出内存、句柄、多屏拓扑与近期运行日志用于排查问题",
            272.0,
        );
        let btn_export = DipRect::from_xywh(act_card.right - 252.0, act_card.top + 19.0, 126.0, 30.0);
        let btn_logs = DipRect::from_xywh(act_card.right - 118.0, act_card.top + 19.0, 102.0, 30.0);
        draw_button(
            canvas,
            theme,
            btn_export,
            "导出诊断快照",
            true,
            self.hovered == Some(ControlId::ExportDiagnostics),
        );
        draw_button(
            canvas,
            theme,
            btn_logs,
            "打开日志目录",
            false,
            self.hovered == Some(ControlId::OpenLogsDir),
        );
        self.hits
            .push(HitRegion::new(ControlId::ExportDiagnostics, btn_export));
        self.hits.push(HitRegion::new(ControlId::OpenLogsDir, btn_logs));

        if let Some(banner) = self.status_banner.as_deref() {
            let banner_rect = DipRect::from_xywh(x, row4_y + 78.0, w, 30.0);
            canvas.fill_rounded_rect(banner_rect, 6.0, theme.badge_bg);
            canvas.draw_text(
                banner,
                banner_rect.inset(12.0, 0.0),
                TextStyle {
                    size_dip: 12.0,
                    weight: FontWeight::Regular,
                    align: TextAlign::Leading,
                    vcenter: true,
                    wrap: false,
                    color: theme.text_primary,
                },
            );
        }
    }
}

impl FluentWindowDelegate for SettingsWindowView {
    fn on_paint(
        &mut self,
        canvas: &mut dyn Canvas2D,
        width_dip: f32,
        height_dip: f32,
        is_dark: bool,
        mica_active: bool,
    ) {
        self.hits.clear();
        let theme = FluentTheme::resolve(is_dark, mica_active);
        canvas.clear(theme.window_clear);
        self.paint_sidebar(canvas, &theme, height_dip);
        self.paint_content(canvas, &theme, width_dip, height_dip);
    }

    fn on_mouse_move(&mut self, pt: DipPoint) -> bool {
        let next = hit_test(&self.hits, pt);
        if next != self.hovered {
            self.hovered = next;
            true
        } else {
            false
        }
    }

    fn on_mouse_down(&mut self, _pt: DipPoint) -> bool {
        false
    }

    fn on_mouse_up(&mut self, pt: DipPoint) -> bool {
        if let Some(id) = hit_test(&self.hits, pt) {
            self.handle_click(id);
            return true;
        }
        // 点击空白处退出快捷键录制态并恢复已注册热键
        if self.cancel_hotkey_recording() {
            self.status_banner = Some(String::from("已取消快捷键录制"));
            return true;
        }
        false
    }

    fn on_mouse_wheel(&mut self, delta: i16) -> bool {
        let next = (self.scroll_y - f32::from(delta) * 0.25).clamp(0.0, 260.0);
        if (next - self.scroll_y).abs() > 0.5 {
            self.scroll_y = next;
            true
        } else {
            false
        }
    }

    fn on_key_down(&mut self, vk: u32, mods: KeyModifiers) -> bool {
        let Some(slot) = self.recording_hotkey else {
            return false;
        };
        if vk == 0x1B {
            self.cancel_hotkey_recording();
            self.status_banner = Some(String::from("已取消快捷键录制"));
            return true;
        }
        if HotkeySpec::is_modifier_vk(vk) {
            // 仅按下修饰键时保持等待主键，消费按键避免系统蜂鸣
            return true;
        }
        let candidate = HotkeySpec::with_modifiers(mods.ctrl, mods.alt, mods.shift, mods.win, vk);
        match self.shared.borrow_mut().update_hotkey_slot(slot, candidate) {
            Ok(msg) => {
                self.recording_hotkey = None;
                self.status_banner = Some(msg);
            }
            Err(err_msg) => {
                self.status_banner = Some(err_msg);
            }
        }
        true
    }

    fn on_focus_lost(&mut self) -> bool {
        if self.cancel_hotkey_recording() {
            self.status_banner = Some(String::from("窗口失焦，已自动退出快捷键录制"));
            true
        } else {
            false
        }
    }

    fn on_timer(&mut self) -> bool {
        if self.active_tab == SettingsTab::Diagnostics {
            self.cached_health = sample_resource_health();
            return true;
        }
        false
    }

    fn on_theme_changed(&mut self, is_dark: bool) {
        self.shared.borrow().logger.log(
            LogLevel::Debug,
            LogDomain::Ui,
            &format!("settings_theme_changed is_dark={is_dark}"),
        );
    }

    fn on_closed(&mut self) {
        self.cancel_hotkey_recording();
        let after = sample_resource_health();
        let mut st = self.shared.borrow_mut();
        st.open_window = None;
        let suspected_leak = st.leak_detector.record_after_close(after);
        let level = if suspected_leak {
            LogLevel::Error
        } else {
            LogLevel::Info
        };
        st.logger.log(
            level,
            LogDomain::Ui,
            &format!(
                "settings_closed working_set_kb={} delta_ws_kb={} gdi={} user={} handles={} suspected_handle_leak={}",
                after.working_set_kb,
                after.working_set_kb as i64 - self.before_open_health.working_set_kb as i64,
                after.gdi_objects,
                after.user_objects,
                after.handle_count,
                suspected_leak
            ),
        );
    }
}

/// 构造共享应用运行时状态（供主程序装配阶段调用）
pub fn build_shared_state(
    app_version: &str,
    version_code: u32,
    config: AppConfig,
    paths: AppPaths,
    logger: AsyncLogger,
) -> Rc<RefCell<AppSharedState>> {
    let os_info = query_windows_version();
    let pin_mgr = PinWindowManager::new(logger.clone());
    let screenshot = Rc::new(ScreenshotCoordinator::new(pin_mgr, logger.clone()));
    Rc::new(RefCell::new(AppSharedState {
        app_version: app_version.to_string(),
        version_code,
        os_version: os_info.display_text,
        is_elevated: is_current_process_elevated(),
        config,
        paths,
        logger,
        hook_histogram: LatencyHistogram::new(),
        leak_detector: HandleLeakDetector::new(),
        screenshot,
        host_control: None,
        open_window: None,
        on_pause_changed: None,
    }))
}
