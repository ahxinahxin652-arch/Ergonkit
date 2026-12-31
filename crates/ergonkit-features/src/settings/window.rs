//! 按需创建与销毁的纯原生 Fluent 设置窗口与诊断面板
//!
//! @description 仅在用户打开设置时创建固定 500×500 DIP 置顶 Win32 HWND 与轻量软件 Direct2D 表面；
//!              支持全局暂停（实时解绑/恢复全部全局热键与禁用托盘截图）、单语言按需加载（en/zh-CN/zh-TW/ja/ko）、
//!              经典三态深浅色主题、GitHub 外链入口、未开放页禁用（IDC_NO）、纯 Direct2D 下拉选择框、
//!              精确动态垂直滚动条、按需诊断采样定时器及关窗即释放资源与句柄泄露核验
//! @author Ahxin
//! @date 2026-12-29

use std::cell::RefCell;
use std::rc::Rc;

use ergonkit_core::common::{
    AppConfig, AppLanguage, AutostartMode, DipPoint, DipRect, HandleLeakDetector, HotkeySlot,
    HotkeySpec, LatencyHistogram, LocaleCatalog, LogDomain, LogLevel, ResourceHealthSnapshot,
    TextKey, ThemeMode,
};
use ergonkit_core::screenshot::{MAX_GROUP_NAME_CHARS, MAX_PERSISTED_GROUPS};
use ergonkit_platform::diagnostics::{
    export_diagnostics_snapshot, sample_resource_health, AsyncLogger, DiagnosticsExportContext,
};
use ergonkit_platform::graphics::{Canvas2D, FontWeight, TextAlign, TextStyle};
use ergonkit_platform::win32::{
    create_fluent_window, is_current_process_elevated, is_system_dark_mode, load_locale_on_demand,
    open_in_explorer, open_url, query_windows_version, save_config, AppPaths, FluentWindowDelegate,
    FluentWindowHandle, FluentWindowOptions, HostControlHandle, HotkeyAction, KeyModifiers,
    PinGroupStore, SystemClock, TrayGroupEntry, WindowCursor,
};
use ergonkit_ui::theme::FluentTheme;
use ergonkit_ui::widgets::{
    draw_badge, draw_button, draw_compact_metric_card, draw_compact_page_title,
    draw_compact_setting_card, draw_dropdown_popup, draw_dropdown_trigger, draw_hotkey_recorder,
    draw_inline_text_input, draw_link_button, draw_micro_icon_button, draw_nav_item,
    draw_radio_dot, draw_segmented_control, draw_toggle_switch, draw_vertical_scrollbar, hit_test,
    DropdownMenuLayout, HitRegion, MicroIcon, MicroIconTone, ScrollBarMetrics,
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

    const fn text_key(self) -> TextKey {
        match self {
            Self::General => TextKey::TabGeneral,
            Self::Screenshot => TextKey::TabScreenshot,
            Self::Gesture => TextKey::TabGesture,
            Self::Clicker => TextKey::TabClicker,
            Self::Diagnostics => TextKey::TabDiagnostics,
        }
    }

    /// 尚未正式开发完成的模块（v2.0.0 鼠标手势 / v3.0.0 鼠标连点）禁止点击切换
    const fn is_disabled(self) -> bool {
        matches!(self, Self::Gesture | Self::Clicker)
    }
}

/// 主线程内共享的应用运行时状态（在托盘宿主与按需设置窗之间零锁同步）
///
/// @description 集中持有配置、唯一按需单语言资源池、日志器、路径、性能直方图、句柄泄露检测器与当前活跃设置窗句柄
/// @author Ahxin
/// @date 2026-12-29
pub struct AppSharedState {
    pub app_version: String,
    pub version_code: u32,
    pub os_version: String,
    pub is_elevated: bool,
    pub config: AppConfig,
    pub paths: AppPaths,
    pub logger: AsyncLogger,
    pub locale: Rc<RefCell<LocaleCatalog>>,
    pub hook_histogram: LatencyHistogram,
    pub leak_detector: HandleLeakDetector,
    pub group_store: Rc<RefCell<PinGroupStore>>,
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
    /// 将最新贴图分组摘要同步至系统托盘二级菜单与悬停提示
    pub fn sync_tray_groups(&self) {
        let Some(ref host) = self.host_control else {
            return;
        };
        let entries: Vec<TrayGroupEntry> = self
            .group_store
            .borrow()
            .summaries()
            .into_iter()
            .map(|s| TrayGroupEntry {
                name: s.name,
                is_default: s.is_default,
                item_count: s.item_count,
                is_active: s.is_active,
            })
            .collect();
        host.set_tray_groups(entries);
    }

    /// 切换当前激活贴图分组（同步关闭旧非默认组画册释放显存、刷新托盘提示与设置窗）
    pub fn switch_active_group(&self, group_id: &str) -> bool {
        let changed = self.group_store.borrow_mut().set_active_group(group_id);
        if changed {
            self.screenshot
                .pin_manager()
                .borrow_mut()
                .on_active_group_switched(group_id);
            self.sync_tray_groups();
            if let Some(ref win) = self.open_window {
                win.request_repaint();
            }
        }
        changed
    }

    /// 将当前配置的全局暂停态、全局热键与托盘快捷键文案即时同步至宿主窗口
    ///
    /// @description 当 `global_paused == true` 时彻底解绑全部系统热键，避免游戏/全屏应用按键被截获且杜绝误触截图
    pub fn sync_hotkeys_and_tray(&self) {
        let Some(ref host) = self.host_control else {
            return;
        };
        host.set_tray_paused(self.config.general.global_paused);
        host.set_tray_hotkey_labels(
            self.config.screenshot.capture_hotkey.display_label(),
            self.config.screenshot.quick_capture_hotkey.display_label(),
            self.config.screenshot.pin_hotkey.display_label(),
        );

        if self.config.general.global_paused {
            host.unbind_hotkey(HotkeyAction::ScreenshotCapture);
            host.unbind_hotkey(HotkeyAction::ScreenshotQuickCapture);
            host.unbind_hotkey(HotkeyAction::ScreenshotPin);
            host.unbind_hotkey(HotkeyAction::ClickerToggle);
            return;
        }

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
        if self.config.general.global_paused {
            return;
        }
        if let Some(ref host) = self.host_control {
            host.suspend_hotkeys();
        }
    }

    /// 恢复此前挂起的全局热键（全局暂停开启时保持全解绑状态）
    pub fn resume_global_hotkeys(&self) {
        if self.config.general.global_paused {
            return;
        }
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
        let loc_rc = Rc::clone(&self.locale);
        let loc = loc_rc.borrow();

        if let Err(err_key) = candidate.validate_binding() {
            return Err(loc.get(err_key).to_string());
        }
        if let Some(other) = self.config.find_hotkey_conflict(slot, candidate) {
            return Err(loc.fmt2(
                TextKey::HotkeyConflict,
                &candidate.display_label(),
                loc.get(other.text_key()),
            ));
        }

        let action = slot_to_action(slot);
        let paused = self.config.general.global_paused;
        let should_register = !paused
            && match slot {
                HotkeySlot::ScreenshotCapture
                | HotkeySlot::ScreenshotQuickCapture
                | HotkeySlot::ScreenshotPin => self.config.screenshot.enabled,
                HotkeySlot::ClickerToggle => self.config.clicker.enabled,
            };

        if should_register {
            if let Some(ref host) = self.host_control {
                if host.probe_hotkey_available(action, candidate).is_err() {
                    return Err(loc.fmt1(TextKey::HotkeyOsOccupied, &candidate.display_label()));
                }
            }
        }

        let slot_name = loc.get(slot.text_key()).to_string();
        let label = candidate.display_label();
        let ok_msg = loc.fmt2(TextKey::HotkeySaved, &slot_name, &label);
        drop(loc);

        self.config.set_hotkey(slot, candidate);
        self.persist_config();

        if let Some(ref host) = self.host_control {
            if should_register {
                let _ = host.bind_hotkey(action, candidate);
                let _ = host.resume_hotkeys();
            }
            host.set_tray_hotkey_labels(
                self.config.screenshot.capture_hotkey.display_label(),
                self.config.screenshot.quick_capture_hotkey.display_label(),
                self.config.screenshot.pin_hotkey.display_label(),
            );
        }

        self.logger.log(
            LogLevel::Info,
            LogDomain::Config,
            &format!("hotkey_updated action={} key={label}", action.log_key()),
        );
        Ok(ok_msg)
    }

    /// 切换全局暂停状态：立刻解绑/恢复全部全局热键、同步托盘灰显状态与落盘
    pub fn set_global_paused(&mut self, paused: bool) {
        if self.config.general.global_paused == paused {
            return;
        }
        self.config.general.global_paused = paused;
        self.persist_config();
        self.sync_hotkeys_and_tray();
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

    /// 按需热切换界面语言：仅加载新选中的 1 种语言包并立即 Drop 释放旧语言 Arena 内存
    pub fn set_language(&mut self, lang: AppLanguage) {
        if self.locale.borrow().language() == lang && self.config.general.language == Some(lang) {
            return;
        }
        self.config.general.language = Some(lang);
        self.persist_config();

        let (new_catalog, source) = load_locale_on_demand(lang, &self.paths.data_dir);
        let arena_bytes = new_catalog.heap_bytes();
        let win_title = new_catalog.get(TextKey::SettingsWindowTitle).to_string();
        let default_group_label = new_catalog.get(TextKey::GroupDefaultName).to_string();
        // 原地替换共享单语言容器，旧语言 Arena 在此立刻 Drop 归还内存
        *self.locale.borrow_mut() = new_catalog;
        self.group_store
            .borrow_mut()
            .sync_default_group_label(&default_group_label);

        self.sync_tray_groups();
        if let Some(ref host) = self.host_control {
            host.refresh_tray_locale();
        }
        if let Some(ref win) = self.open_window {
            win.set_title(&win_title);
            win.set_text_locale(lang.dwrite_locale());
            win.request_repaint();
        }
        self.logger.log(
            LogLevel::Info,
            LogDomain::Ui,
            &format!(
                "locale_switched lang={} source={} arena_bytes={arena_bytes}",
                lang.code(),
                source.as_str()
            ),
        );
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
    let (initial_dark, win_title, dwrite_locale) = {
        let st = shared.borrow();
        let loc = st.locale.borrow();
        (
            st.config.general.theme.resolve_is_dark(system_dark),
            loc.get(TextKey::SettingsWindowTitle).to_string(),
            loc.language().dwrite_locale(),
        )
    };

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
        initial_locale: dwrite_locale,
        // 默认停留在「常规」页，不启动后台定时采样，切入「诊断与日志」页时按需开启
        timer_ms: None,
    };

    match create_fluent_window(&win_title, options, delegate) {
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
    Language,
    Autostart,
    LogLevel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ControlId {
    Tab(SettingsTab),
    DisabledTab(SettingsTab),
    ToggleGlobalPause,
    SelectLanguage(AppLanguage),
    SetThemeMode(ThemeMode),
    ToggleDropdown(DropdownKind),
    DropdownMenuSurface,
    SelectAutostart(AutostartMode),
    OpenDataDir,
    OpenGithubLink,
    ToggleScreenshotEnabled,
    ToggleSmartSnap,
    RecordHotkey(HotkeySlot),
    GroupAddStart,
    GroupInlineInput,
    GroupInlineConfirm,
    GroupInlineCancel,
    GroupSelect(usize),
    GroupOpenDir(usize),
    GroupRenameStart(usize),
    GroupClear(usize),
    GroupDelete(usize),
    SelectLogLevel(LogLevel),
    ExportDiagnostics,
    OpenLogsDir,
    ScrollBarTrack,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum GroupEditMode {
    Adding,
    Renaming(String),
}

const AUTOSTART_OPTIONS: [(AutostartMode, TextKey); 3] = [
    (AutostartMode::Disabled, TextKey::AutostartDisabled),
    (AutostartMode::StandardUser, TextKey::AutostartStandard),
    (AutostartMode::ElevatedTask, TextKey::AutostartElevated),
];

const LOG_LEVEL_OPTIONS: [(LogLevel, &str); 3] = [
    (LogLevel::Info, "Info"),
    (LogLevel::Debug, "Debug"),
    (LogLevel::Trace, "Trace"),
];

fn autostart_text_key(mode: AutostartMode) -> TextKey {
    match mode {
        AutostartMode::Disabled => TextKey::AutostartDisabled,
        AutostartMode::StandardUser => TextKey::AutostartStandard,
        AutostartMode::ElevatedTask => TextKey::AutostartElevated,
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
    group_edit: Option<GroupEditMode>,
    group_input: String,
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
            hits: Vec::with_capacity(40),
            cached_health: sample_resource_health(),
            before_open_health,
            system_is_dark,
            status_banner: None,
            recording_hotkey: None,
            group_edit: None,
            group_input: String::new(),
            open_dropdown: None,
            dropdown_trigger_rect: None,
            scroll_y: 0.0,
            viewport_h: SETTINGS_WINDOW_HEIGHT_DIP,
            content_h: 0.0,
            scrollbar: None,
            scrollbar_drag_offset: None,
        }
    }

    fn locale_rc(&self) -> Rc<RefCell<LocaleCatalog>> {
        Rc::clone(&self.shared.borrow().locale)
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

    fn cancel_group_edit(&mut self) -> bool {
        if self.group_edit.take().is_some() {
            self.group_input.clear();
            true
        } else {
            false
        }
    }

    fn commit_group_edit(&mut self) {
        let Some(mode) = self.group_edit.clone() else {
            return;
        };
        let input = self.group_input.trim().to_string();
        let loc_rc = self.locale_rc();
        if input.is_empty() {
            let loc = loc_rc.borrow();
            self.status_banner = Some(loc.get(TextKey::GroupErrEmptyName).to_string());
            return;
        }
        match mode {
            GroupEditMode::Adding => {
                let res = self.shared.borrow().group_store.borrow_mut().add_group(&input);
                let loc = loc_rc.borrow();
                match res {
                    Ok(meta) => {
                        self.group_edit = None;
                        self.group_input.clear();
                        self.status_banner = Some(loc.fmt1(TextKey::GroupCreated, &meta.name));
                        drop(loc);
                        self.shared.borrow().sync_tray_groups();
                    }
                    Err(_) => {
                        self.status_banner = Some(loc.fmt1(
                            TextKey::GroupErrLimit,
                            &MAX_PERSISTED_GROUPS.to_string(),
                        ));
                    }
                }
            }
            GroupEditMode::Renaming(gid) => {
                let res = self
                    .shared
                    .borrow()
                    .group_store
                    .borrow_mut()
                    .rename_group(&gid, &input);
                let loc = loc_rc.borrow();
                match res {
                    Ok(name) => {
                        self.group_edit = None;
                        self.group_input.clear();
                        self.status_banner = Some(loc.fmt1(TextKey::GroupRenamed, &name));
                        drop(loc);
                        self.shared.borrow().sync_tray_groups();
                    }
                    Err(_) => {
                        self.status_banner = Some(loc.get(TextKey::GroupErrEmptyName).to_string());
                    }
                }
            }
        }
    }

    fn group_id_at(&self, idx: usize) -> Option<(String, String, bool)> {
        self.shared
            .borrow()
            .group_store
            .borrow()
            .registry()
            .groups()
            .get(idx)
            .map(|g| (g.id.clone(), g.name.clone(), g.is_default))
    }

    fn hover_hint_for_banner(&self) -> Option<String> {
        let key = match self.hovered? {
            ControlId::GroupOpenDir(_) => TextKey::GroupActionOpenDir,
            ControlId::GroupRenameStart(_) => TextKey::GroupActionRename,
            ControlId::GroupClear(_) => TextKey::GroupActionClear,
            ControlId::GroupDelete(_) => TextKey::GroupActionDelete,
            _ => return None,
        };
        Some(self.locale_rc().borrow().get(key).to_string())
    }

    /// 精确计算当前标签页真实内容总高度（确保滚动条与滚轮边界零延迟、零伪滚动）
    fn measure_active_tab_height(&self) -> f32 {
        let header_h = 26.0 + 12.0;
        let has_banner = self.status_banner.is_some()
            || (self.active_tab == SettingsTab::Screenshot
                && self.hover_hint_for_banner().is_some());
        let banner_extra = if has_banner { 36.0 } else { 0.0 };
        let body_h = match self.active_tab {
            // 6 张紧凑单行卡 (46 DIP) + 5 个间距 (10 DIP)：全局暂停 / 语言 / 外观主题 / 开机自启 / 数据目录 / 关于
            SettingsTab::General => 6.0 * 46.0 + 5.0 * 10.0 + banner_extra,
            // 2 张开关卡 (46 DIP) + 1 张 3 行热键分组卡 (132 DIP) + 分组管理卡 (标题36 + 可选输入38 + N*38) + 间距
            SettingsTab::Screenshot => {
                let group_count = self
                    .shared
                    .borrow()
                    .group_store
                    .borrow()
                    .registry()
                    .groups()
                    .len() as f32;
                let edit_row_h = if self.group_edit.is_some() { 38.0 } else { 0.0 };
                let groups_card_h = 36.0 + edit_row_h + group_count * 38.0;
                46.0 + 10.0 + 46.0 + 10.0 + 132.0 + 10.0 + groups_card_h + 10.0 + banner_extra
            }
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
            ControlId::GroupInlineInput
                | ControlId::GroupInlineConfirm
                | ControlId::GroupInlineCancel
                | ControlId::GroupAddStart
                | ControlId::GroupRenameStart(_)
        ) {
            self.cancel_group_edit();
        }
        if !matches!(
            id,
            ControlId::ToggleDropdown(_)
                | ControlId::SelectLanguage(_)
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
            ControlId::SelectLanguage(lang) => {
                self.open_dropdown = None;
                self.status_banner = None;
                self.shared.borrow_mut().set_language(lang);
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
                    let loc_rc = self.locale_rc();
                    let loc = loc_rc.borrow();
                    self.status_banner = Some(loc.fmt1(TextKey::ErrOpenDir, &e.to_string()));
                }
            }
            ControlId::OpenGithubLink => {
                if let Err(e) = open_url(GITHUB_REPO_URL) {
                    let loc_rc = self.locale_rc();
                    let loc = loc_rc.borrow();
                    self.status_banner = Some(loc.fmt1(TextKey::ErrOpenUrl, &e.to_string()));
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
                let loc_rc = self.locale_rc();
                let loc = loc_rc.borrow();
                if self.recording_hotkey == Some(slot) {
                    let cancelled = loc.get(TextKey::HotkeyCancelled).to_string();
                    drop(loc);
                    self.cancel_hotkey_recording();
                    self.status_banner = Some(cancelled);
                } else {
                    let prompt = loc.fmt1(TextKey::HotkeyPromptPress, loc.get(slot.text_key()));
                    drop(loc);
                    self.recording_hotkey = Some(slot);
                    self.shared.borrow().suspend_global_hotkeys();
                    self.status_banner = Some(prompt);
                }
            }
            ControlId::GroupAddStart => {
                let count = self
                    .shared
                    .borrow()
                    .group_store
                    .borrow()
                    .registry()
                    .persisted_group_count();
                if count >= MAX_PERSISTED_GROUPS {
                    let loc_rc = self.locale_rc();
                    let loc = loc_rc.borrow();
                    self.status_banner = Some(loc.fmt1(
                        TextKey::GroupErrLimit,
                        &MAX_PERSISTED_GROUPS.to_string(),
                    ));
                } else {
                    self.group_edit = Some(GroupEditMode::Adding);
                    self.group_input.clear();
                    self.status_banner = None;
                }
            }
            ControlId::GroupInlineInput => {}
            ControlId::GroupInlineConfirm => {
                self.commit_group_edit();
            }
            ControlId::GroupInlineCancel => {
                self.cancel_group_edit();
            }
            ControlId::GroupSelect(idx) => {
                if let Some((gid, gname, _)) = self.group_id_at(idx) {
                    if self.shared.borrow().switch_active_group(&gid) {
                        let loc_rc = self.locale_rc();
                        let loc = loc_rc.borrow();
                        self.status_banner = Some(loc.fmt1(TextKey::GroupSwitched, &gname));
                    }
                }
            }
            ControlId::GroupOpenDir(idx) => {
                if let Some((gid, _, false)) = self.group_id_at(idx) {
                    let dir = self.shared.borrow().group_store.borrow().group_dir(&gid);
                    let _ = std::fs::create_dir_all(&dir);
                    if let Err(e) = open_in_explorer(&dir) {
                        let loc_rc = self.locale_rc();
                        let loc = loc_rc.borrow();
                        self.status_banner = Some(loc.fmt1(TextKey::ErrOpenDir, &e.to_string()));
                    }
                }
            }
            ControlId::GroupRenameStart(idx) => {
                if let Some((gid, gname, false)) = self.group_id_at(idx) {
                    self.group_edit = Some(GroupEditMode::Renaming(gid));
                    self.group_input = gname;
                    self.status_banner = None;
                }
            }
            ControlId::GroupClear(idx) => {
                if let Some((gid, gname, false)) = self.group_id_at(idx) {
                    let cleared = self.shared.borrow().group_store.borrow_mut().clear_group(&gid);
                    if cleared > 0 {
                        self.shared
                            .borrow()
                            .screenshot
                            .pin_manager()
                            .borrow_mut()
                            .close_gallery_for_group(&gid);
                        self.shared.borrow().sync_tray_groups();
                        let loc_rc = self.locale_rc();
                        let loc = loc_rc.borrow();
                        self.status_banner = Some(loc.fmt2(
                            TextKey::GroupCleared,
                            &gname,
                            &cleared.to_string(),
                        ));
                    }
                }
            }
            ControlId::GroupDelete(idx) => {
                if let Some((gid, _, false)) = self.group_id_at(idx) {
                    self.shared
                        .borrow()
                        .screenshot
                        .pin_manager()
                        .borrow_mut()
                        .close_gallery_for_group(&gid);
                    let res = self.shared.borrow().group_store.borrow_mut().delete_group(&gid);
                    if let Ok((name, _)) = res {
                        self.shared.borrow().sync_tray_groups();
                        let loc_rc = self.locale_rc();
                        let loc = loc_rc.borrow();
                        self.status_banner = Some(loc.fmt1(TextKey::GroupDeleted, &name));
                    }
                }
            }
            ControlId::SelectLogLevel(level) => {
                self.open_dropdown = None;
                self.shared.borrow_mut().set_log_level(level);
                let loc_rc = self.locale_rc();
                let loc = loc_rc.borrow();
                self.status_banner = Some(loc.fmt1(TextKey::DiagLogLevelChanged, level.as_str()));
            }
            ControlId::ExportDiagnostics => {
                let res = self.shared.borrow().export_diagnostics();
                let loc_rc = self.locale_rc();
                let loc = loc_rc.borrow();
                self.status_banner = Some(match res {
                    Ok(path) => loc.fmt1(TextKey::DiagExportOk, &path),
                    Err(e) => loc.fmt1(TextKey::DiagExportErr, &e),
                });
            }
            ControlId::OpenLogsDir => {
                let dir = self.shared.borrow().paths.logs_dir.clone();
                if let Err(e) = open_in_explorer(&dir) {
                    let loc_rc = self.locale_rc();
                    let loc = loc_rc.borrow();
                    self.status_banner = Some(loc.fmt1(TextKey::ErrOpenDir, &e.to_string()));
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
        canvas.draw_line(
            14.0,
            45.0,
            SIDEBAR_WIDTH_DIP - 14.0,
            45.0,
            theme.divider,
            1.0,
        );

        let loc_rc = self.locale_rc();
        let loc = loc_rc.borrow();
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
                loc.get(tab.text_key()),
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
        let loc_rc = self.locale_rc();
        let loc = loc_rc.borrow();

        draw_compact_page_title(
            canvas,
            theme,
            DipRect::from_xywh(x, y, w, 26.0),
            loc.get(TextKey::TabGeneral),
        );

        let (paused, theme_mode, autostart, app_version) = {
            let st = self.shared.borrow();
            (
                st.config.general.global_paused,
                st.config.general.theme,
                st.config.general.autostart,
                st.app_version.clone(),
            )
        };
        let active_lang = loc.language();
        let version_line = format!("{} v{app_version}", loc.get(TextKey::GeneralAboutPrefix));

        let mut cy = y + 38.0;

        // 1. 全局暂停
        let c1 = DipRect::from_xywh(x, cy, w, 46.0);
        draw_compact_setting_card(canvas, theme, c1, loc.get(TextKey::GeneralGlobalPause), 70.0);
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

        // 2. 语言（置于全局暂停下方，按需仅加载选中单语言资源包）
        let c_lang = DipRect::from_xywh(x, cy, w, 46.0);
        draw_compact_setting_card(canvas, theme, c_lang, loc.get(TextKey::GeneralLanguage), 132.0);
        let dd_lang = DipRect::from_xywh(c_lang.right - 122.0, c_lang.top + 9.0, 108.0, 28.0);
        let lang_open = self.open_dropdown == Some(DropdownKind::Language);
        draw_dropdown_trigger(
            canvas,
            theme,
            dd_lang,
            active_lang.native_label(),
            lang_open,
            self.hovered == Some(ControlId::ToggleDropdown(DropdownKind::Language)),
        );
        self.hits.push(HitRegion::new(
            ControlId::ToggleDropdown(DropdownKind::Language),
            dd_lang,
        ));
        if lang_open {
            self.dropdown_trigger_rect = Some(dd_lang);
        }
        cy += 56.0;

        // 3. 外观主题（经典三态：跟随系统 / 浅色 / 深色）
        let c2 = DipRect::from_xywh(x, cy, w, 46.0);
        draw_compact_setting_card(canvas, theme, c2, loc.get(TextKey::GeneralTheme), 192.0);
        let seg_track = DipRect::from_xywh(c2.right - 188.0, c2.top + 9.0, 174.0, 28.0);
        let seg_rects = [
            DipRect::from_xywh(seg_track.left + 2.0, seg_track.top + 2.0, 68.0, 24.0),
            DipRect::from_xywh(seg_track.left + 72.0, seg_track.top + 2.0, 49.0, 24.0),
            DipRect::from_xywh(seg_track.left + 123.0, seg_track.top + 2.0, 49.0, 24.0),
        ];
        let seg_labels = [
            loc.get(TextKey::ThemeSystem),
            loc.get(TextKey::ThemeLight),
            loc.get(TextKey::ThemeDark),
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

        // 4. 开机自启（复用纯 Direct2D 下拉选择框）
        let c3 = DipRect::from_xywh(x, cy, w, 46.0);
        draw_compact_setting_card(canvas, theme, c3, loc.get(TextKey::GeneralAutostart), 132.0);
        let dd_auto = DipRect::from_xywh(c3.right - 122.0, c3.top + 9.0, 108.0, 28.0);
        let auto_open = self.open_dropdown == Some(DropdownKind::Autostart);
        draw_dropdown_trigger(
            canvas,
            theme,
            dd_auto,
            loc.get(autostart_text_key(autostart)),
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

        // 5. 数据目录
        let c4 = DipRect::from_xywh(x, cy, w, 46.0);
        draw_compact_setting_card(canvas, theme, c4, loc.get(TextKey::GeneralDataDir), 104.0);
        let btn_dir = DipRect::from_xywh(c4.right - 96.0, c4.top + 9.0, 82.0, 28.0);
        draw_button(
            canvas,
            theme,
            btn_dir,
            loc.get(TextKey::GeneralOpenDir),
            false,
            self.hovered == Some(ControlId::OpenDataDir),
        );
        self.hits
            .push(HitRegion::new(ControlId::OpenDataDir, btn_dir));
        cy += 56.0;

        // 6. 关于 Ergonkit + 右侧 GitHub 链接按钮（矢量外链图标）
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

        drop(loc);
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
        let loc_rc = self.locale_rc();
        let loc = loc_rc.borrow();

        draw_compact_page_title(
            canvas,
            theme,
            DipRect::from_xywh(x, y, w, 26.0),
            loc.get(TextKey::TabScreenshot),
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
        draw_compact_setting_card(canvas, theme, c1, loc.get(TextKey::ScreenshotEnable), 70.0);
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
        draw_compact_setting_card(canvas, theme, c2, loc.get(TextKey::ScreenshotSmartSnap), 70.0);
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

        let hk_rows: [(HotkeySlot, &str); 3] = [
            (HotkeySlot::ScreenshotCapture, &cap_hk),
            (HotkeySlot::ScreenshotQuickCapture, &quick_hk),
            (HotkeySlot::ScreenshotPin, &pin_hk),
        ];

        let placeholder = loc.get(TextKey::HotkeyRecordingPlaceholder);
        let recorder_w = 148.0;
        for (idx, (slot, label)) in hk_rows.iter().enumerate() {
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
                loc.get(slot.text_key()),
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
                placeholder,
                self.recording_hotkey == Some(*slot),
                self.hovered == Some(cid),
            );
            self.hits.push(HitRegion::new(cid, rec_rect));
        }
        cy += hk_card_h + 10.0;

        // 4. 贴图分组管理卡片（严格 344 DIP 精简对齐：单选圆点 + 省略号裁剪组名 + 数量胶囊 + 4 枚 22×22 纯矢量微图标，零溢出）
        let summaries = self.shared.borrow().group_store.borrow().summaries();
        let persisted_count = summaries.iter().filter(|g| !g.is_default).count();
        let edit_row_h = if self.group_edit.is_some() { 38.0 } else { 0.0 };
        let row_h_grp = 38.0;
        let header_h_grp = 36.0;
        let grp_card_h = header_h_grp + edit_row_h + (summaries.len() as f32) * row_h_grp;
        let c4 = DipRect::from_xywh(x, cy, w, grp_card_h);
        canvas.fill_rounded_rect(c4, 8.0, theme.card_bg);
        canvas.stroke_rounded_rect(c4, 8.0, theme.card_border, 1.0);

        // 卡片标题行：左标题（省略裁剪）+ 右侧紧凑「+ 新建」按钮
        canvas.draw_text(
            loc.get(TextKey::GroupSectionTitle),
            DipRect::new(c4.left + 14.0, c4.top, c4.right - 84.0, c4.top + header_h_grp),
            TextStyle {
                size_dip: 13.0,
                weight: FontWeight::SemiBold,
                align: TextAlign::Leading,
                vcenter: true,
                wrap: false,
                color: theme.text_primary,
            },
        );
        let add_btn = DipRect::from_xywh(c4.right - 76.0, c4.top + 6.0, 64.0, 24.0);
        let add_disabled = persisted_count >= MAX_PERSISTED_GROUPS;
        draw_button(
            canvas,
            theme,
            add_btn,
            loc.get(TextKey::GroupAddButton),
            false,
            !add_disabled && self.hovered == Some(ControlId::GroupAddStart),
        );
        if !add_disabled {
            self.hits.push(HitRegion::new(ControlId::GroupAddStart, add_btn));
        }

        let mut row_y = c4.top + header_h_grp;

        // 可选内联新建/重命名输入行（零额外弹窗，宽敞不拥挤）
        if self.group_edit.is_some() {
            canvas.draw_line(c4.left + 12.0, row_y, c4.right - 12.0, row_y, theme.divider, 1.0);
            let input_rect = DipRect::from_xywh(c4.left + 12.0, row_y + 5.0, (w - 88.0).max(120.0), 28.0);
            draw_inline_text_input(
                canvas,
                theme,
                input_rect,
                &self.group_input,
                loc.get(TextKey::GroupNamePlaceholder),
                true,
            );
            self.hits
                .push(HitRegion::new(ControlId::GroupInlineInput, input_rect));

            let ok_btn = DipRect::from_xywh(c4.right - 68.0, row_y + 5.0, 26.0, 28.0);
            draw_micro_icon_button(
                canvas,
                theme,
                ok_btn,
                MicroIcon::Check,
                self.hovered == Some(ControlId::GroupInlineConfirm),
                false,
                MicroIconTone::Primary,
            );
            self.hits
                .push(HitRegion::new(ControlId::GroupInlineConfirm, ok_btn));

            let cancel_btn = DipRect::from_xywh(c4.right - 38.0, row_y + 5.0, 26.0, 28.0);
            draw_micro_icon_button(
                canvas,
                theme,
                cancel_btn,
                MicroIcon::Cancel,
                self.hovered == Some(ControlId::GroupInlineCancel),
                false,
                MicroIconTone::Neutral,
            );
            self.hits
                .push(HitRegion::new(ControlId::GroupInlineCancel, cancel_btn));
            row_y += edit_row_h;
        }

        // 各分组单行排布：所有文本区域均为精确子矩形 + DirectWrite 省略号硬裁剪，绝不溢出组件宽度
        for (idx, g) in summaries.iter().enumerate() {
            canvas.draw_line(c4.left + 12.0, row_y, c4.right - 12.0, row_y, theme.divider, 1.0);

            let row_rect = DipRect::from_xywh(c4.left, row_y, w, row_h_grp);
            let sel_id = ControlId::GroupSelect(idx);
            let row_hovered = self.hovered == Some(sel_id);
            if g.is_active {
                canvas.fill_rounded_rect(row_rect.inset(4.0, 3.0), 6.0, theme.nav_selected_bg);
            } else if row_hovered {
                canvas.fill_rounded_rect(row_rect.inset(4.0, 3.0), 6.0, theme.nav_hover_bg);
            }

            draw_radio_dot(canvas, theme, c4.left + 20.0, row_y + row_h_grp * 0.5, g.is_active);

            if g.is_default {
                let badge_rect = DipRect::from_xywh(c4.right - 70.0, row_y + 9.0, 58.0, 20.0);
                let name_rect =
                    DipRect::new(c4.left + 34.0, row_y, badge_rect.left - 8.0, row_y + row_h_grp);
                canvas.draw_text(
                    &g.name,
                    name_rect,
                    TextStyle {
                        size_dip: 13.0,
                        weight: if g.is_active {
                            FontWeight::SemiBold
                        } else {
                            FontWeight::Regular
                        },
                        align: TextAlign::Leading,
                        vcenter: true,
                        wrap: false,
                        color: theme.text_primary,
                    },
                );
                draw_badge(canvas, theme, badge_rect, loc.get(TextKey::GroupNotSaved), false);
                self.hits.push(HitRegion::new(sel_id, row_rect));
            } else {
                // 4 枚 22×22 矢量微图标紧靠右缘（总宽 100 DIP + 右边距 10 DIP），中间 36 DIP 数量胶囊，左侧 154+ DIP 组名
                let btn_y = row_y + 8.0;
                let dir_rect = DipRect::from_xywh(c4.right - 108.0, btn_y, 22.0, 22.0);
                let ren_rect = DipRect::from_xywh(c4.right - 82.0, btn_y, 22.0, 22.0);
                let clr_rect = DipRect::from_xywh(c4.right - 56.0, btn_y, 22.0, 22.0);
                let del_rect = DipRect::from_xywh(c4.right - 30.0, btn_y, 22.0, 22.0);
                let count_rect = DipRect::from_xywh(c4.right - 150.0, row_y + 9.0, 36.0, 20.0);
                let name_rect =
                    DipRect::new(c4.left + 34.0, row_y, count_rect.left - 8.0, row_y + row_h_grp);

                canvas.draw_text(
                    &g.name,
                    name_rect,
                    TextStyle {
                        size_dip: 13.0,
                        weight: if g.is_active {
                            FontWeight::SemiBold
                        } else {
                            FontWeight::Regular
                        },
                        align: TextAlign::Leading,
                        vcenter: true,
                        wrap: false,
                        color: theme.text_primary,
                    },
                );

                let count_text = if g.item_count > 999 {
                    String::from("999+")
                } else {
                    g.item_count.to_string()
                };
                draw_badge(canvas, theme, count_rect, &count_text, g.item_count > 0);

                let select_hit = DipRect::new(c4.left, row_y, dir_rect.left - 2.0, row_y + row_h_grp);
                self.hits.push(HitRegion::new(sel_id, select_hit));

                draw_micro_icon_button(
                    canvas,
                    theme,
                    dir_rect,
                    MicroIcon::Folder,
                    self.hovered == Some(ControlId::GroupOpenDir(idx)),
                    false,
                    MicroIconTone::Neutral,
                );
                self.hits
                    .push(HitRegion::new(ControlId::GroupOpenDir(idx), dir_rect));

                draw_micro_icon_button(
                    canvas,
                    theme,
                    ren_rect,
                    MicroIcon::Rename,
                    self.hovered == Some(ControlId::GroupRenameStart(idx)),
                    false,
                    MicroIconTone::Neutral,
                );
                self.hits
                    .push(HitRegion::new(ControlId::GroupRenameStart(idx), ren_rect));

                let clear_disabled = g.item_count == 0;
                draw_micro_icon_button(
                    canvas,
                    theme,
                    clr_rect,
                    MicroIcon::Clear,
                    !clear_disabled && self.hovered == Some(ControlId::GroupClear(idx)),
                    clear_disabled,
                    MicroIconTone::Destructive,
                );
                if !clear_disabled {
                    self.hits
                        .push(HitRegion::new(ControlId::GroupClear(idx), clr_rect));
                }

                draw_micro_icon_button(
                    canvas,
                    theme,
                    del_rect,
                    MicroIcon::Delete,
                    self.hovered == Some(ControlId::GroupDelete(idx)),
                    false,
                    MicroIconTone::Destructive,
                );
                self.hits
                    .push(HitRegion::new(ControlId::GroupDelete(idx), del_rect));
            }

            row_y += row_h_grp;
        }

        cy += grp_card_h + 10.0;

        drop(loc);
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
        let loc_rc = self.locale_rc();
        let loc = loc_rc.borrow();

        draw_compact_page_title(
            canvas,
            theme,
            DipRect::from_xywh(x, y, w, 26.0),
            loc.get(TextKey::TabDiagnostics),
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
            loc.get(TextKey::DiagPrivateWs),
            &format!("{pws_mb:.2} MB"),
            &loc.fmt1(TextKey::DiagTotalWs, &format!("{total_ws_mb:.1}")),
            ws_color,
        );
        draw_compact_metric_card(
            canvas,
            theme,
            DipRect::from_xywh(x + col_w + gap, cy, col_w, card_h),
            loc.get(TextKey::DiagPrivateCommit),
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
            loc.get(TextKey::DiagHookStandby).to_string()
        } else {
            loc.fmt2(
                TextKey::DiagHookSamples,
                &hook_stats.samples.to_string(),
                &hook_stats.slow_events_over_500us.to_string(),
            )
        };
        draw_compact_metric_card(
            canvas,
            theme,
            DipRect::from_xywh(x, cy, col_w, card_h),
            loc.get(TextKey::DiagHookP99),
            &hook_val,
            &hook_sub,
            hook_color,
        );
        draw_compact_metric_card(
            canvas,
            theme,
            DipRect::from_xywh(x + col_w + gap, cy, col_w, card_h),
            loc.get(TextKey::DiagHandlesGui),
            &format!("{} / {}", health.gdi_objects, health.user_objects),
            &loc.fmt1(TextKey::DiagHandlesKernel, &health.handle_count.to_string()),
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
            loc.get(TextKey::DiagPermAdmin)
        } else {
            loc.get(TextKey::DiagPermStandard)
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
        draw_compact_setting_card(canvas, theme, log_card, loc.get(TextKey::DiagLogLevel), 122.0);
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
        draw_compact_setting_card(canvas, theme, act_card, loc.get(TextKey::DiagLogsCard), 182.0);
        let btn_export = DipRect::from_xywh(act_card.right - 174.0, act_card.top + 10.0, 76.0, 28.0);
        let btn_logs = DipRect::from_xywh(act_card.right - 90.0, act_card.top + 10.0, 76.0, 28.0);
        draw_button(
            canvas,
            theme,
            btn_export,
            loc.get(TextKey::DiagExportSnapshot),
            true,
            self.hovered == Some(ControlId::ExportDiagnostics),
        );
        draw_button(
            canvas,
            theme,
            btn_logs,
            loc.get(TextKey::DiagLogsDir),
            false,
            self.hovered == Some(ControlId::OpenLogsDir),
        );
        self.hits
            .push(HitRegion::new(ControlId::ExportDiagnostics, btn_export));
        self.hits
            .push(HitRegion::new(ControlId::OpenLogsDir, btn_logs));
        cy += 58.0;

        drop(loc);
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
        let hover_hint = if self.active_tab == SettingsTab::Screenshot {
            self.hover_hint_for_banner()
        } else {
            None
        };
        let text = hover_hint.as_deref().or(self.status_banner.as_deref());
        if let Some(banner) = text {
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

        let loc_rc = self.locale_rc();
        let loc = loc_rc.borrow();

        match kind {
            DropdownKind::Language => {
                let current = loc.language();
                let selected_idx = AppLanguage::ALL
                    .iter()
                    .position(|&l| l == current)
                    .unwrap_or(0);
                let hovered_idx = match self.hovered {
                    Some(ControlId::SelectLanguage(l)) => {
                        AppLanguage::ALL.iter().position(|&x| x == l)
                    }
                    _ => None,
                };
                let labels = [
                    AppLanguage::ALL[0].native_label(),
                    AppLanguage::ALL[1].native_label(),
                    AppLanguage::ALL[2].native_label(),
                    AppLanguage::ALL[3].native_label(),
                    AppLanguage::ALL[4].native_label(),
                ];
                let layout = DropdownMenuLayout::compute(trigger, viewport_h, labels.len());
                draw_dropdown_popup(canvas, theme, &layout, &labels, selected_idx, hovered_idx);
                self.hits
                    .push(HitRegion::new(ControlId::DropdownMenuSurface, layout.menu_rect));
                for (idx, &lang) in AppLanguage::ALL.iter().enumerate() {
                    self.hits.push(HitRegion::new(
                        ControlId::SelectLanguage(lang),
                        layout.item_rect(idx),
                    ));
                }
            }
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
                    loc.get(AUTOSTART_OPTIONS[0].1),
                    loc.get(AUTOSTART_OPTIONS[1].1),
                    loc.get(AUTOSTART_OPTIONS[2].1),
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
            Some(ControlId::GroupInlineInput) => WindowCursor::IBeam,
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
                id @ (ControlId::SelectLanguage(_)
                | ControlId::SelectAutostart(_)
                | ControlId::SelectLogLevel(_)
                | ControlId::ToggleDropdown(_)),
            ) = hit
            {
                self.handle_click(id);
                return true;
            }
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
        if self.cancel_hotkey_recording() {
            let loc_rc = self.locale_rc();
            let loc = loc_rc.borrow();
            self.status_banner = Some(loc.get(TextKey::HotkeyCancelled).to_string());
            return true;
        }
        self.cancel_group_edit()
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
        if self.group_edit.is_some() {
            match vk {
                0x1B => {
                    self.cancel_group_edit();
                    return true;
                }
                0x0D => {
                    self.commit_group_edit();
                    return true;
                }
                0x08 => {
                    self.group_input.pop();
                    return true;
                }
                _ => return false,
            }
        }
        let Some(slot) = self.recording_hotkey else {
            return false;
        };
        if vk == 0x1B {
            self.cancel_hotkey_recording();
            let loc_rc = self.locale_rc();
            let loc = loc_rc.borrow();
            self.status_banner = Some(loc.get(TextKey::HotkeyCancelled).to_string());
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

    fn on_char(&mut self, ch: char) -> bool {
        if self.group_edit.is_none() || ch.is_control() {
            return false;
        }
        if self.group_input.chars().count() < MAX_GROUP_NAME_CHARS {
            self.group_input.push(ch);
            return true;
        }
        false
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
            let loc_rc = self.locale_rc();
            let loc = loc_rc.borrow();
            self.status_banner = Some(loc.get(TextKey::HotkeyFocusLost).to_string());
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
    locale: Rc<RefCell<LocaleCatalog>>,
) -> Rc<RefCell<AppSharedState>> {
    let os_info = query_windows_version();
    let group_store = {
        let loc = locale.borrow();
        let default_name = loc.get(TextKey::GroupDefaultName).to_string();
        let store = PinGroupStore::load_or_init(
            paths.pins_data_dir.clone(),
            &default_name,
            |i| loc.fmt1(TextKey::GroupPresetName, &i.to_string()),
            logger.clone(),
        );
        Rc::new(RefCell::new(store))
    };
    let pin_mgr = PinWindowManager::new(logger.clone(), Rc::clone(&locale), Rc::clone(&group_store));
    let screenshot = Rc::new(ScreenshotCoordinator::new(pin_mgr, logger.clone()));
    Rc::new(RefCell::new(AppSharedState {
        app_version: app_version.to_string(),
        version_code,
        os_version: os_info.display_text,
        is_elevated: is_current_process_elevated(),
        config,
        paths,
        logger,
        locale,
        hook_histogram: LatencyHistogram::new(),
        leak_detector: HandleLeakDetector::new(),
        group_store,
        screenshot,
        host_control: None,
        open_window: None,
        on_pause_changed: None,
    }))
}
