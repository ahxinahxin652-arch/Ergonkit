//! 按需创建与销毁的纯原生 Fluent 设置窗口与诊断面板
//!
//! @description 仅在用户打开设置时创建固定 500×500 DIP 置顶 Win32 HWND 与轻量软件 Direct2D 表面；
//!              支持深/浅/跟随系统主题热切换、GitHub 外链入口、未开放页禁用（IDC_NO）、纯 Direct2D 下拉选择框、
//!              精确动态垂直滚动条、按需诊断采样定时器及关窗即释放资源与句柄泄露核验
//! @author Ahxin
//! @date 2026-12-29

use std::cell::RefCell;
use std::rc::Rc;

use ergonkit_core::common::{
    AppConfig, AutostartMode, DipPoint, DipRect, HandleLeakDetector, HotkeySlot, HotkeySpec,
    LatencyHistogram, LogDomain, LogLevel, ResourceHealthSnapshot, ThemeMode,
};
use ergonkit_platform::diagnostics::{
    export_diagnostics_snapshot, sample_resource_health, AsyncLogger, DiagnosticsExportContext,
};
use ergonkit_platform::graphics::{Canvas2D, FontWeight, TextAlign, TextStyle};
use ergonkit_platform::win32::{
    create_fluent_window, is_current_process_elevated, is_system_dark_mode, open_in_explorer,
    open_url, query_windows_version, save_config, AppPaths, FluentWindowDelegate,
    FluentWindowHandle, FluentWindowOptions, HostControlHandle, HotkeyAction, KeyModifiers,
    SystemClock, WindowCursor,
};
use ergonkit_ui::theme::FluentTheme;
use ergonkit_ui::widgets::{
    draw_badge, draw_button, draw_compact_metric_card, draw_compact_page_title,
    draw_compact_setting_card, draw_dropdown_popup, draw_dropdown_trigger, draw_hotkey_recorder,
    draw_link_button, draw_nav_item, draw_segmented_control, draw_toggle_switch,
    draw_vertical_scrollbar, hit_test, DropdownMenuLayout, HitRegion, ScrollBarMetrics,
};

use crate::screenshot::{PinWindowManager, ScreenshotCoordinator};

/// Ergonkit 项目开源仓库地址（常规页「关于」卡片右侧链接按钮直达）
const GITHUB_REPO_URL: &str = "https://github.com/ahxinahxin652-arch/Ergonkit";

/// 设置窗口固定尺寸与紧凑布局常量（500×500 DIP 避免拖拽缩放引发软件后备缓冲重分配）
const SETTINGS_WINDOW_WIDTH_DIP: f32 = 500.0;
const SETTINGS_WINDOW_HEIGHT_DIP: f32 = 500.0;
const SIDEBAR_WIDTH_DIP: f32 = 122.0;
const CONTENT_PAD_LEFT: f32 = 16.0;
const CONTENT_PAD_RIGHT: f32 = 18.0;
const CONTENT_PAD_TOP: f32 = 16.0;
const CONTENT_PAD_BOTTOM: f32 = 16.0;
const DIAGNOSTICS_REFRESH_MS: u32 = 2000;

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

    /// 尚未正式开发完成的模块（v2.0.0 鼠标手势 / v3.0.0 鼠标连点）禁止点击切换
    const fn is_disabled(self) -> bool {
        matches!(self, Self::Gesture | Self::Clicker)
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
                        "快捷键 {} 已被系统或其他程序占用 ({e})",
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

/// 打开或激活按需原生设置窗口（固定 500×500 DIP、置顶、无缩放与最小化/最大化按键）
///
/// @description 若窗口已存在直接前置激活；否则按需创建并记录打开耗时与内存基线至 [UI] 日志
/// @author Ahxin
/// @date 2026-12-29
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
    let system_dark = is_system_dark_mode();
    let initial_dark = shared
        .borrow()
        .config
        .general
        .theme
        .resolve_is_dark(system_dark);

    let delegate = Box::new(SettingsWindowView::new(
        Rc::clone(shared),
        before_health,
        system_dark,
    ));
    let options = FluentWindowOptions {
        width_dip: SETTINGS_WINDOW_WIDTH_DIP,
        height_dip: SETTINGS_WINDOW_HEIGHT_DIP,
        resizable: false,
        topmost: true,
        initial_dark: Some(initial_dark),
        // 默认停留在「常规」页，不启动后台定时采样，切入「诊断与日志」页时按需开启
        timer_ms: None,
    };

    match create_fluent_window("Ergonkit 设置", options, delegate) {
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
enum DropdownKind {
    Autostart,
    LogLevel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ControlId {
    Tab(SettingsTab),
    DisabledTab(SettingsTab),
    ToggleGlobalPause,
    SetThemeMode(ThemeMode),
    ToggleDropdown(DropdownKind),
    DropdownMenuSurface,
    SelectAutostart(AutostartMode),
    OpenDataDir,
    OpenGithubLink,
    ToggleScreenshotEnabled,
    ToggleSmartSnap,
    RecordHotkey(HotkeySlot),
    SelectLogLevel(LogLevel),
    ExportDiagnostics,
    OpenLogsDir,
    ScrollBarTrack,
}

const AUTOSTART_OPTIONS: [(AutostartMode, &str); 3] = [
    (AutostartMode::Disabled, "关闭"),
    (AutostartMode::StandardUser, "普通启动"),
    (AutostartMode::ElevatedTask, "管理员启动"),
];

const LOG_LEVEL_OPTIONS: [(LogLevel, &str); 3] = [
    (LogLevel::Info, "Info"),
    (LogLevel::Debug, "Debug"),
    (LogLevel::Trace, "Trace"),
];

fn autostart_label(mode: AutostartMode) -> &'static str {
    match mode {
        AutostartMode::Disabled => "关闭",
        AutostartMode::StandardUser => "普通启动",
        AutostartMode::ElevatedTask => "管理员启动",
    }
}

struct SettingsWindowView {
    shared: Rc<RefCell<AppSharedState>>,
    active_tab: SettingsTab,
    hovered: Option<ControlId>,
    hits: Vec<HitRegion<ControlId>>,
    cached_health: ResourceHealthSnapshot,
    before_open_health: ResourceHealthSnapshot,
    system_is_dark: bool,
    status_banner: Option<String>,
    recording_hotkey: Option<HotkeySlot>,
    open_dropdown: Option<DropdownKind>,
    dropdown_trigger_rect: Option<DipRect>,
    scroll_y: f32,
    viewport_h: f32,
    content_h: f32,
    scrollbar: Option<ScrollBarMetrics>,
    scrollbar_drag_offset: Option<f32>,
}

impl SettingsWindowView {
    fn new(
        shared: Rc<RefCell<AppSharedState>>,
        before_open_health: ResourceHealthSnapshot,
        system_is_dark: bool,
    ) -> Self {
        Self {
            shared,
            active_tab: SettingsTab::General,
            hovered: None,
            hits: Vec::with_capacity(32),
            cached_health: sample_resource_health(),
            before_open_health,
            system_is_dark,
            status_banner: None,
            recording_hotkey: None,
            open_dropdown: None,
            dropdown_trigger_rect: None,
            scroll_y: 0.0,
            viewport_h: SETTINGS_WINDOW_HEIGHT_DIP,
            content_h: 0.0,
            scrollbar: None,
            scrollbar_drag_offset: None,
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

    fn sync_diagnostics_timer(&self) {
        let interval = if self.active_tab == SettingsTab::Diagnostics {
            Some(DIAGNOSTICS_REFRESH_MS)
        } else {
            None
        };
        if let Some(win) = self.shared.borrow().open_window.as_ref() {
            win.set_timer(interval);
        }
    }

    /// 精确计算当前标签页真实内容总高度（确保滚动条与滚轮边界零延迟、零伪滚动）
    fn measure_active_tab_height(&self) -> f32 {
        let header_h = 26.0 + 12.0;
        let banner_extra = if self.status_banner.is_some() {
            36.0
        } else {
            0.0
        };
        let body_h = match self.active_tab {
            // 5 张紧凑单行卡 (46 DIP) + 4 个间距 (10 DIP)
            SettingsTab::General => 5.0 * 46.0 + 4.0 * 10.0 + banner_extra,
            // 2 张开关卡 (46 DIP) + 1 张 3 行热键分组卡 (132 DIP) + 2 个间距 (10 DIP)
            SettingsTab::Screenshot => 46.0 + 10.0 + 46.0 + 10.0 + 132.0 + banner_extra,
            // 2 行指标栅格 (72×2 + 8) + 权限构建横条 (44) + 日志级别卡 (46) + 诊断日志卡 (48) + 间距
            SettingsTab::Diagnostics => {
                72.0 + 8.0 + 72.0 + 8.0 + 44.0 + 10.0 + 46.0 + 10.0 + 48.0 + banner_extra
            }
            SettingsTab::Gesture | SettingsTab::Clicker => 0.0,
        };
        CONTENT_PAD_TOP + header_h + body_h + CONTENT_PAD_BOTTOM
    }

    fn handle_click(&mut self, id: ControlId) {
        if matches!(
            id,
            ControlId::DisabledTab(_) | ControlId::ScrollBarTrack | ControlId::DropdownMenuSurface
        ) {
            return;
        }
        if !matches!(id, ControlId::RecordHotkey(_)) {
            self.cancel_hotkey_recording();
        }
        if !matches!(
            id,
            ControlId::ToggleDropdown(_)
                | ControlId::SelectAutostart(_)
                | ControlId::SelectLogLevel(_)
        ) {
            self.open_dropdown = None;
        }

        match id {
            ControlId::Tab(tab) => {
                if tab.is_disabled() || self.active_tab == tab {
                    return;
                }
                self.active_tab = tab;
                self.scroll_y = 0.0;
                self.status_banner = None;
                self.open_dropdown = None;
                if tab == SettingsTab::Diagnostics {
                    self.cached_health = sample_resource_health();
                }
                self.sync_diagnostics_timer();
            }
            ControlId::DisabledTab(_)
            | ControlId::ScrollBarTrack
            | ControlId::DropdownMenuSurface => {}
            ControlId::ToggleGlobalPause => {
                let next = !self.shared.borrow().config.general.global_paused;
                self.shared.borrow_mut().set_global_paused(next);
            }
            ControlId::SetThemeMode(mode) => {
                let effective_dark = {
                    let mut st = self.shared.borrow_mut();
                    if st.config.general.theme == mode {
                        return;
                    }
                    st.config.general.theme = mode;
                    st.persist_config();
                    mode.resolve_is_dark(self.system_is_dark)
                };
                if let Some(win) = self.shared.borrow().open_window.as_ref() {
                    win.set_dark_titlebar(effective_dark);
                }
            }
            ControlId::ToggleDropdown(kind) => {
                self.open_dropdown = if self.open_dropdown == Some(kind) {
                    None
                } else {
                    Some(kind)
                };
            }
            ControlId::SelectAutostart(mode) => {
                self.open_dropdown = None;
                let mut st = self.shared.borrow_mut();
                st.config.general.autostart = mode;
                st.persist_config();
            }
            ControlId::OpenDataDir => {
                let dir = self.shared.borrow().paths.data_dir.clone();
                if let Err(e) = open_in_explorer(&dir) {
                    self.status_banner = Some(format!("打开目录失败：{e}"));
                }
            }
            ControlId::OpenGithubLink => {
                if let Err(e) = open_url(GITHUB_REPO_URL) {
                    self.status_banner = Some(format!("打开 GitHub 失败：{e}"));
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
                        "请按下「{}」快捷键，按 Esc 取消",
                        slot.label()
                    ));
                }
            }
            ControlId::SelectLogLevel(level) => {
                self.open_dropdown = None;
                self.shared.borrow_mut().set_log_level(level);
                self.status_banner = Some(format!("日志级别已切换为 {}", level.as_str()));
            }
            ControlId::ExportDiagnostics => {
                let res = self.shared.borrow().export_diagnostics();
                self.status_banner = Some(match res {
                    Ok(path) => format!("快照已导出：{path}"),
                    Err(e) => format!("导出失败：{e}"),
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
        let sidebar_rect = DipRect::from_xywh(0.0, 0.0, SIDEBAR_WIDTH_DIP, height);
        canvas.fill_rounded_rect(sidebar_rect, 0.0, theme.sidebar_bg);
        canvas.draw_line(
            SIDEBAR_WIDTH_DIP,
            0.0,
            SIDEBAR_WIDTH_DIP,
            height,
            theme.divider,
            1.0,
        );

        let brand_rect = DipRect::from_xywh(14.0, 14.0, SIDEBAR_WIDTH_DIP - 24.0, 26.0);
        canvas.draw_text(
            "Ergonkit",
            brand_rect,
            TextStyle {
                size_dip: 16.0,
                weight: FontWeight::Bold,
                align: TextAlign::Leading,
                vcenter: true,
                wrap: false,
                color: theme.text_primary,
            },
        );
        canvas.draw_line(14.0, 45.0, SIDEBAR_WIDTH_DIP - 14.0, 45.0, theme.divider, 1.0);

        let mut y = 54.0;
        for tab in SettingsTab::ALL {
            let item_rect = DipRect::from_xywh(8.0, y, SIDEBAR_WIDTH_DIP - 16.0, 34.0);
            let disabled = tab.is_disabled();
            let id = if disabled {
                ControlId::DisabledTab(tab)
            } else {
                ControlId::Tab(tab)
            };
            draw_nav_item(
                canvas,
                theme,
                item_rect,
                tab.label(),
                !disabled && self.active_tab == tab,
                self.hovered == Some(id),
                disabled,
            );
            self.hits.push(HitRegion::new(id, item_rect));
            y += 38.0;
        }
    }

    fn paint_content(
        &mut self,
        canvas: &mut dyn Canvas2D,
        theme: &FluentTheme,
        width: f32,
        height: f32,
    ) {
        let content_x = SIDEBAR_WIDTH_DIP;
        let content_w = (width - content_x).max(240.0);
        canvas.fill_rounded_rect(
            DipRect::from_xywh(content_x, 0.0, content_w, height),
            0.0,
            theme.content_bg,
        );

        self.viewport_h = height;
        self.content_h = self.measure_active_tab_height();
        let max_scroll = (self.content_h - height).max(0.0);
        self.scroll_y = self.scroll_y.clamp(0.0, max_scroll);
        self.scrollbar = ScrollBarMetrics::compute(width, height, self.content_h, self.scroll_y);

        let card_x = content_x + CONTENT_PAD_LEFT;
        let card_w = (content_w - CONTENT_PAD_LEFT - CONTENT_PAD_RIGHT).max(200.0);
        let y0 = CONTENT_PAD_TOP - self.scroll_y;
        self.dropdown_trigger_rect = None;

        match self.active_tab {
            SettingsTab::General => self.paint_general_tab(canvas, theme, card_x, y0, card_w),
            SettingsTab::Screenshot => self.paint_screenshot_tab(canvas, theme, card_x, y0, card_w),
            SettingsTab::Diagnostics => {
                self.paint_diagnostics_tab(canvas, theme, card_x, y0, card_w);
            }
            SettingsTab::Gesture | SettingsTab::Clicker => {}
        }

        // 仅在内容真实超出视口高度时绘制极简垂直圆角滚动条
        if let Some(sb) = self.scrollbar {
            draw_vertical_scrollbar(
                canvas,
                theme,
                &sb,
                self.hovered == Some(ControlId::ScrollBarTrack),
                self.scrollbar_drag_offset.is_some(),
            );
            self.hits
                .push(HitRegion::new(ControlId::ScrollBarTrack, sb.track_rect));
        }

        // 浮动下拉菜单最后绘制并最后压入命中表，保证永远浮于所有卡片和滚动条之上
        self.paint_active_dropdown_overlay(canvas, theme, height);
    }

    fn paint_general_tab(
        &mut self,
        canvas: &mut dyn Canvas2D,
        theme: &FluentTheme,
        x: f32,
        y: f32,
        w: f32,
    ) {
        draw_compact_page_title(canvas, theme, DipRect::from_xywh(x, y, w, 26.0), "常规");

        let (paused, theme_mode, autostart, version_line) = {
            let st = self.shared.borrow();
            (
                st.config.general.global_paused,
                st.config.general.theme,
                st.config.general.autostart,
                format!("关于 Ergonkit v{}", st.app_version),
            )
        };

        let mut cy = y + 38.0;

        // 1. 全局暂停
        let c1 = DipRect::from_xywh(x, cy, w, 46.0);
        draw_compact_setting_card(canvas, theme, c1, "全局暂停", 70.0);
        let sw1 = DipRect::from_xywh(c1.right - 56.0, c1.top + 12.0, 42.0, 22.0);
        draw_toggle_switch(
            canvas,
            theme,
            sw1,
            paused,
            self.hovered == Some(ControlId::ToggleGlobalPause),
        );
        self.hits
            .push(HitRegion::new(ControlId::ToggleGlobalPause, sw1));
        cy += 56.0;

        // 2. 外观主题（经典三态：跟随系统 / 浅色 / 深色）
        let c2 = DipRect::from_xywh(x, cy, w, 46.0);
        draw_compact_setting_card(canvas, theme, c2, "外观主题", 186.0);
        let seg_track = DipRect::from_xywh(c2.right - 180.0, c2.top + 9.0, 166.0, 28.0);
        let seg_rects = [
            DipRect::from_xywh(seg_track.left + 2.0, seg_track.top + 2.0, 66.0, 24.0),
            DipRect::from_xywh(seg_track.left + 70.0, seg_track.top + 2.0, 46.0, 24.0),
            DipRect::from_xywh(seg_track.left + 118.0, seg_track.top + 2.0, 46.0, 24.0),
        ];
        let seg_labels = [
            ThemeMode::System.label(),
            ThemeMode::Light.label(),
            ThemeMode::Dark.label(),
        ];
        let selected_idx = ThemeMode::ALL
            .iter()
            .position(|&m| m == theme_mode)
            .unwrap_or(0);
        let hovered_idx = match self.hovered {
            Some(ControlId::SetThemeMode(m)) => ThemeMode::ALL.iter().position(|&x| x == m),
            _ => None,
        };
        draw_segmented_control(
            canvas,
            theme,
            seg_track,
            &seg_rects,
            &seg_labels,
            selected_idx,
            hovered_idx,
        );
        for (&mode, &r) in ThemeMode::ALL.iter().zip(seg_rects.iter()) {
            self.hits.push(HitRegion::new(ControlId::SetThemeMode(mode), r));
        }
        cy += 56.0;

        // 3. 开机自启（复用纯 Direct2D 下拉选择框）
        let c3 = DipRect::from_xywh(x, cy, w, 46.0);
        draw_compact_setting_card(canvas, theme, c3, "开机自启", 132.0);
        let dd_auto = DipRect::from_xywh(c3.right - 122.0, c3.top + 9.0, 108.0, 28.0);
        let auto_open = self.open_dropdown == Some(DropdownKind::Autostart);
        draw_dropdown_trigger(
            canvas,
            theme,
            dd_auto,
            autostart_label(autostart),
            auto_open,
            self.hovered == Some(ControlId::ToggleDropdown(DropdownKind::Autostart)),
        );
        self.hits.push(HitRegion::new(
            ControlId::ToggleDropdown(DropdownKind::Autostart),
            dd_auto,
        ));
        if auto_open {
            self.dropdown_trigger_rect = Some(dd_auto);
        }
        cy += 56.0;

        // 4. 数据目录
        let c4 = DipRect::from_xywh(x, cy, w, 46.0);
        draw_compact_setting_card(canvas, theme, c4, "数据目录", 104.0);
        let btn_dir = DipRect::from_xywh(c4.right - 96.0, c4.top + 9.0, 82.0, 28.0);
        draw_button(
            canvas,
            theme,
            btn_dir,
            "打开目录",
            false,
            self.hovered == Some(ControlId::OpenDataDir),
        );
        self.hits
            .push(HitRegion::new(ControlId::OpenDataDir, btn_dir));
        cy += 56.0;

        // 5. 关于 Ergonkit + 右侧 GitHub 链接按钮（矢量链接图标）
        let c5 = DipRect::from_xywh(x, cy, w, 46.0);
        draw_compact_setting_card(canvas, theme, c5, &version_line, 106.0);
        let btn_github = DipRect::from_xywh(c5.right - 98.0, c5.top + 9.0, 84.0, 28.0);
        draw_link_button(
            canvas,
            theme,
            btn_github,
            "GitHub",
            self.hovered == Some(ControlId::OpenGithubLink),
        );
        self.hits
            .push(HitRegion::new(ControlId::OpenGithubLink, btn_github));
        cy += 56.0;

        self.paint_status_banner(canvas, theme, x, cy, w);
    }

    fn paint_screenshot_tab(
        &mut self,
        canvas: &mut dyn Canvas2D,
        theme: &FluentTheme,
        x: f32,
        y: f32,
        w: f32,
    ) {
        draw_compact_page_title(
            canvas,
            theme,
            DipRect::from_xywh(x, y, w, 26.0),
            "截图与贴图",
        );

        let (enabled, smart_snap, cap_hk, quick_hk, pin_hk) = {
            let st = self.shared.borrow();
            (
                st.config.screenshot.enabled,
                st.config.screenshot.smart_window_snap,
                st.config.screenshot.capture_hotkey.display_label(),
                st.config.screenshot.quick_capture_hotkey.display_label(),
                st.config.screenshot.pin_hotkey.display_label(),
            )
        };

        let mut cy = y + 38.0;

        // 1. 启用截图与贴图
        let c1 = DipRect::from_xywh(x, cy, w, 46.0);
        draw_compact_setting_card(canvas, theme, c1, "启用截图与贴图", 70.0);
        let sw1 = DipRect::from_xywh(c1.right - 56.0, c1.top + 12.0, 42.0, 22.0);
        draw_toggle_switch(
            canvas,
            theme,
            sw1,
            enabled,
            self.hovered == Some(ControlId::ToggleScreenshotEnabled),
        );
        self.hits
            .push(HitRegion::new(ControlId::ToggleScreenshotEnabled, sw1));
        cy += 56.0;

        // 2. 自动吸附窗口
        let c2 = DipRect::from_xywh(x, cy, w, 46.0);
        draw_compact_setting_card(canvas, theme, c2, "自动吸附窗口", 70.0);
        let sw2 = DipRect::from_xywh(c2.right - 56.0, c2.top + 12.0, 42.0, 22.0);
        draw_toggle_switch(
            canvas,
            theme,
            sw2,
            smart_snap,
            self.hovered == Some(ControlId::ToggleSmartSnap),
        );
        self.hits
            .push(HitRegion::new(ControlId::ToggleSmartSnap, sw2));
        cy += 56.0;

        // 3. 快捷键分组卡片（普通截图 / 快速截图 / 桌面贴图，纯净单行无灰色附文）
        let row_h = 44.0;
        let hk_card_h = row_h * 3.0;
        let c3 = DipRect::from_xywh(x, cy, w, hk_card_h);
        canvas.fill_rounded_rect(c3, 8.0, theme.card_bg);
        canvas.stroke_rounded_rect(c3, 8.0, theme.card_border, 1.0);

        let hk_rows: [(HotkeySlot, &str, &str); 3] = [
            (HotkeySlot::ScreenshotCapture, "普通截图", &cap_hk),
            (HotkeySlot::ScreenshotQuickCapture, "快速截图", &quick_hk),
            (HotkeySlot::ScreenshotPin, "桌面贴图", &pin_hk),
        ];

        let recorder_w = 148.0;
        for (idx, (slot, title, label)) in hk_rows.iter().enumerate() {
            let ry = c3.top + (idx as f32) * row_h;
            if idx > 0 {
                canvas.draw_line(
                    c3.left + 14.0,
                    ry,
                    c3.right - 14.0,
                    ry,
                    theme.divider,
                    1.0,
                );
            }
            let text_right = (c3.right - recorder_w - 22.0).max(c3.left + 84.0);
            canvas.draw_text(
                title,
                DipRect::new(c3.left + 14.0, ry, text_right, ry + row_h),
                TextStyle {
                    size_dip: 13.5,
                    weight: FontWeight::SemiBold,
                    align: TextAlign::Leading,
                    vcenter: true,
                    wrap: false,
                    color: theme.text_primary,
                },
            );

            let rec_rect =
                DipRect::from_xywh(c3.right - recorder_w - 14.0, ry + 8.0, recorder_w, 28.0);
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

        self.paint_status_banner(canvas, theme, x, cy, w);
    }

    fn paint_diagnostics_tab(
        &mut self,
        canvas: &mut dyn Canvas2D,
        theme: &FluentTheme,
        x: f32,
        y: f32,
        w: f32,
    ) {
        draw_compact_page_title(
            canvas,
            theme,
            DipRect::from_xywh(x, y, w, 26.0),
            "诊断与日志",
        );

        let (active_level, is_elevated, hook_stats, build_badge) = {
            let st = self.shared.borrow();
            (
                st.logger.level(),
                st.is_elevated,
                st.hook_histogram.snapshot(),
                format!("v{} · b{}", st.app_version, st.version_code),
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

        let gap = 8.0;
        let col_w = (w - gap) * 0.5;
        let card_h = 72.0;
        let mut cy = y + 38.0;

        // 第 1 行：专用内存 + 私有提交内存
        draw_compact_metric_card(
            canvas,
            theme,
            DipRect::from_xywh(x, cy, col_w, card_h),
            "专用内存",
            &format!("{pws_mb:.2} MB"),
            &format!("总工作集 {total_ws_mb:.1} MB"),
            ws_color,
        );
        draw_compact_metric_card(
            canvas,
            theme,
            DipRect::from_xywh(x + col_w + gap, cy, col_w, card_h),
            "私有提交",
            &format!("{:.2} MB", health.private_bytes_mb()),
            &format!("{} KB", health.private_bytes_kb),
            theme.accent,
        );
        cy += card_h + gap;

        // 第 2 行：Hook P99 延迟 + GDI/USER 句柄
        let hook_val = if hook_stats.samples == 0 {
            String::from("0 µs")
        } else {
            format!("{} µs", hook_stats.p99_us)
        };
        let hook_sub = if hook_stats.samples == 0 {
            String::from("待命")
        } else {
            format!("样本 {} · 慢 {}", hook_stats.samples, hook_stats.slow_events_over_500us)
        };
        draw_compact_metric_card(
            canvas,
            theme,
            DipRect::from_xywh(x, cy, col_w, card_h),
            "Hook P99 延迟",
            &hook_val,
            &hook_sub,
            hook_color,
        );
        draw_compact_metric_card(
            canvas,
            theme,
            DipRect::from_xywh(x + col_w + gap, cy, col_w, card_h),
            "GDI / USER 句柄",
            &format!("{} / {}", health.gdi_objects, health.user_objects),
            &format!("内核句柄 {}", health.handle_count),
            theme.status_ok,
        );
        cy += card_h + gap;

        // 第 3 行：进程权限与构建号横条
        let env_card = DipRect::from_xywh(x, cy, w, 44.0);
        canvas.fill_rounded_rect(env_card, 8.0, theme.card_bg);
        canvas.stroke_rounded_rect(env_card, 8.0, theme.card_border, 1.0);
        let perm_dot = if is_elevated {
            theme.status_ok
        } else {
            theme.accent
        };
        canvas.fill_circle(env_card.left + 15.0, env_card.top + 22.0, 3.5, perm_dot);
        let perm_text = if is_elevated {
            "管理员 (High IL)"
        } else {
            "标准用户 (Medium IL)"
        };
        canvas.draw_text(
            perm_text,
            DipRect::new(
                env_card.left + 26.0,
                env_card.top,
                env_card.right - 112.0,
                env_card.bottom,
            ),
            TextStyle {
                size_dip: 13.0,
                weight: FontWeight::SemiBold,
                align: TextAlign::Leading,
                vcenter: true,
                wrap: false,
                color: theme.text_primary,
            },
        );
        draw_badge(
            canvas,
            theme,
            DipRect::from_xywh(env_card.right - 102.0, env_card.top + 10.0, 88.0, 24.0),
            &build_badge,
            true,
        );
        cy += 44.0 + 10.0;

        // 第 4 行：日志级别（下拉框选择）
        let log_card = DipRect::from_xywh(x, cy, w, 46.0);
        draw_compact_setting_card(canvas, theme, log_card, "日志级别", 122.0);
        let dd_log = DipRect::from_xywh(log_card.right - 112.0, log_card.top + 9.0, 98.0, 28.0);
        let log_open = self.open_dropdown == Some(DropdownKind::LogLevel);
        draw_dropdown_trigger(
            canvas,
            theme,
            dd_log,
            active_level.as_str(),
            log_open,
            self.hovered == Some(ControlId::ToggleDropdown(DropdownKind::LogLevel)),
        );
        self.hits.push(HitRegion::new(
            ControlId::ToggleDropdown(DropdownKind::LogLevel),
            dd_log,
        ));
        if log_open {
            self.dropdown_trigger_rect = Some(dd_log);
        }
        cy += 56.0;

        // 第 5 行：诊断日志（精简文案与按钮）
        let act_card = DipRect::from_xywh(x, cy, w, 48.0);
        draw_compact_setting_card(canvas, theme, act_card, "诊断日志", 182.0);
        let btn_export = DipRect::from_xywh(act_card.right - 174.0, act_card.top + 10.0, 76.0, 28.0);
        let btn_logs = DipRect::from_xywh(act_card.right - 90.0, act_card.top + 10.0, 76.0, 28.0);
        draw_button(
            canvas,
            theme,
            btn_export,
            "导出快照",
            true,
            self.hovered == Some(ControlId::ExportDiagnostics),
        );
        draw_button(
            canvas,
            theme,
            btn_logs,
            "日志目录",
            false,
            self.hovered == Some(ControlId::OpenLogsDir),
        );
        self.hits
            .push(HitRegion::new(ControlId::ExportDiagnostics, btn_export));
        self.hits
            .push(HitRegion::new(ControlId::OpenLogsDir, btn_logs));
        cy += 58.0;

        self.paint_status_banner(canvas, theme, x, cy, w);
    }

    fn paint_status_banner(
        &self,
        canvas: &mut dyn Canvas2D,
        theme: &FluentTheme,
        x: f32,
        y: f32,
        w: f32,
    ) {
        if let Some(banner) = self.status_banner.as_deref() {
            let banner_rect = DipRect::from_xywh(x, y, w, 28.0);
            canvas.fill_rounded_rect(banner_rect, 6.0, theme.badge_bg);
            canvas.draw_text(
                banner,
                banner_rect.inset(10.0, 0.0),
                TextStyle {
                    size_dip: 11.5,
                    weight: FontWeight::Regular,
                    align: TextAlign::Leading,
                    vcenter: true,
                    wrap: false,
                    color: theme.text_primary,
                },
            );
        }
    }

    fn paint_active_dropdown_overlay(
        &mut self,
        canvas: &mut dyn Canvas2D,
        theme: &FluentTheme,
        viewport_h: f32,
    ) {
        let (Some(kind), Some(trigger)) = (self.open_dropdown, self.dropdown_trigger_rect) else {
            return;
        };

        match kind {
            DropdownKind::Autostart => {
                let current = self.shared.borrow().config.general.autostart;
                let selected_idx = AUTOSTART_OPTIONS
                    .iter()
                    .position(|(m, _)| *m == current)
                    .unwrap_or(0);
                let hovered_idx = match self.hovered {
                    Some(ControlId::SelectAutostart(m)) => {
                        AUTOSTART_OPTIONS.iter().position(|(x, _)| *x == m)
                    }
                    _ => None,
                };
                let labels = [
                    AUTOSTART_OPTIONS[0].1,
                    AUTOSTART_OPTIONS[1].1,
                    AUTOSTART_OPTIONS[2].1,
                ];
                let layout = DropdownMenuLayout::compute(trigger, viewport_h, labels.len());
                draw_dropdown_popup(canvas, theme, &layout, &labels, selected_idx, hovered_idx);
                self.hits
                    .push(HitRegion::new(ControlId::DropdownMenuSurface, layout.menu_rect));
                for (idx, (mode, _)) in AUTOSTART_OPTIONS.iter().enumerate() {
                    self.hits.push(HitRegion::new(
                        ControlId::SelectAutostart(*mode),
                        layout.item_rect(idx),
                    ));
                }
            }
            DropdownKind::LogLevel => {
                let current = self.shared.borrow().logger.level();
                let selected_idx = LOG_LEVEL_OPTIONS
                    .iter()
                    .position(|(l, _)| *l == current)
                    .unwrap_or(0);
                let hovered_idx = match self.hovered {
                    Some(ControlId::SelectLogLevel(l)) => {
                        LOG_LEVEL_OPTIONS.iter().position(|(x, _)| *x == l)
                    }
                    _ => None,
                };
                let labels = [
                    LOG_LEVEL_OPTIONS[0].1,
                    LOG_LEVEL_OPTIONS[1].1,
                    LOG_LEVEL_OPTIONS[2].1,
                ];
                let layout = DropdownMenuLayout::compute(trigger, viewport_h, labels.len());
                draw_dropdown_popup(canvas, theme, &layout, &labels, selected_idx, hovered_idx);
                self.hits
                    .push(HitRegion::new(ControlId::DropdownMenuSurface, layout.menu_rect));
                for (idx, (lvl, _)) in LOG_LEVEL_OPTIONS.iter().enumerate() {
                    self.hits.push(HitRegion::new(
                        ControlId::SelectLogLevel(*lvl),
                        layout.item_rect(idx),
                    ));
                }
            }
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

    fn cursor(&self) -> WindowCursor {
        if self.scrollbar_drag_offset.is_some() {
            return WindowCursor::Hand;
        }
        match self.hovered {
            Some(ControlId::DisabledTab(_)) => WindowCursor::Forbidden,
            Some(ControlId::DropdownMenuSurface) | None => WindowCursor::Arrow,
            Some(_) => WindowCursor::Hand,
        }
    }

    fn preferred_dark_mode(&self, system_is_dark: bool) -> bool {
        self.shared
            .borrow()
            .config
            .general
            .theme
            .resolve_is_dark(system_is_dark)
    }

    fn on_mouse_move(&mut self, pt: DipPoint) -> bool {
        if let Some(grab_offset) = self.scrollbar_drag_offset {
            if let Some(sb) = self.scrollbar {
                let next = sb.scroll_y_for_thumb_top(pt.y - grab_offset);
                if (next - self.scroll_y).abs() > 0.25 {
                    self.scroll_y = next;
                    return true;
                }
            }
            return false;
        }

        let next = hit_test(&self.hits, pt);
        if next != self.hovered {
            self.hovered = next;
            true
        } else {
            false
        }
    }

    fn on_mouse_down(&mut self, pt: DipPoint) -> bool {
        // 仅当无浮动下拉遮挡且命中滚动条区域时进入滑块拖拽
        if self.open_dropdown.is_none() {
            if let Some(sb) = self.scrollbar {
                if sb.track_rect.contains(pt) {
                    if pt.y >= sb.thumb_rect.top && pt.y <= sb.thumb_rect.bottom {
                        self.scrollbar_drag_offset = Some(pt.y - sb.thumb_rect.top);
                    } else {
                        let half = sb.thumb_rect.height() * 0.5;
                        self.scroll_y = sb.scroll_y_for_thumb_top(pt.y - half);
                        self.scrollbar_drag_offset = Some(half);
                    }
                    return true;
                }
            }
        }
        false
    }

    fn on_mouse_up(&mut self, pt: DipPoint) -> bool {
        if self.scrollbar_drag_offset.take().is_some() {
            self.hovered = hit_test(&self.hits, pt);
            return true;
        }

        let hit = hit_test(&self.hits, pt);
        if self.open_dropdown.is_some() {
            if matches!(hit, Some(ControlId::DropdownMenuSurface)) {
                return false;
            }
            if let Some(
                id @ (ControlId::SelectAutostart(_)
                | ControlId::SelectLogLevel(_)
                | ControlId::ToggleDropdown(_)),
            ) = hit
            {
                self.handle_click(id);
                return true;
            }
            // 下拉展开时点击外部任意位置先收起下拉，不误触发底层开关
            self.open_dropdown = None;
            return true;
        }

        if let Some(id) = hit {
            if matches!(id, ControlId::DisabledTab(_)) {
                return false;
            }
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
        if self.open_dropdown.take().is_some() {
            return true;
        }
        let max_scroll = (self.content_h - self.viewport_h).max(0.0);
        if max_scroll <= 0.5 {
            self.scroll_y = 0.0;
            return false;
        }
        let next = (self.scroll_y - f32::from(delta) * 0.30).clamp(0.0, max_scroll);
        if (next - self.scroll_y).abs() > 0.5 {
            self.scroll_y = next;
            true
        } else {
            false
        }
    }

    fn on_key_down(&mut self, vk: u32, mods: KeyModifiers) -> bool {
        if vk == 0x1B && self.open_dropdown.take().is_some() {
            return true;
        }
        let Some(slot) = self.recording_hotkey else {
            return false;
        };
        if vk == 0x1B {
            self.cancel_hotkey_recording();
            self.status_banner = Some(String::from("已取消快捷键录制"));
            return true;
        }
        if HotkeySpec::is_modifier_vk(vk) {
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
        let mut dirty = false;
        if self.open_dropdown.take().is_some() {
            dirty = true;
        }
        if self.scrollbar_drag_offset.take().is_some() {
            dirty = true;
        }
        if self.cancel_hotkey_recording() {
            self.status_banner = Some(String::from("已自动退出快捷键录制"));
            dirty = true;
        }
        dirty
    }

    fn on_timer(&mut self) -> bool {
        if self.active_tab == SettingsTab::Diagnostics {
            self.cached_health = sample_resource_health();
            return true;
        }
        false
    }

    fn on_theme_changed(&mut self, is_dark: bool) {
        self.system_is_dark = is_dark;
        self.shared.borrow().logger.log(
            LogLevel::Debug,
            LogDomain::Ui,
            &format!("settings_theme_changed system_is_dark={is_dark}"),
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
