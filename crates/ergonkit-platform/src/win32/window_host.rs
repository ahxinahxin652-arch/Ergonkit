//! 原生 Win32 消息宿主窗口与按需 Fluent 设置窗口框架
//!
//! @description 封装隐藏后台托盘/热键消息泵（零轮询 0% CPU）与支持 Win11 Mica / 圆角 / PerMonitorV2 DPI 的按需渲染窗口
//! @author Ahxin
//! @date 2026-12-28

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;
use std::rc::Rc;

use ergonkit_core::common::{
    dip_to_physical, DipPoint, ErgonError, ErgonResult, HotkeySpec, LocaleCatalog, PhysicalSize,
    STANDARD_DPI,
};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWCP_ROUND, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW,
    GetWindowLongPtrW, IsIconic, KillTimer, LoadCursorW, PostMessageW, PostQuitMessage,
    RegisterClassExW, RegisterWindowMessageW, SetCursor, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow, TranslateMessage, CS_HREDRAW,
    CS_VREDRAW,
    CW_USEDEFAULT, GWLP_USERDATA, HICON, HTCLIENT, HTCLOSE, IDC_ARROW, IDC_HAND, IDC_IBEAM,
    IDC_NO, MSG, SWP_NOACTIVATE, SWP_NOZORDER, SW_RESTORE, SW_SHOW, WINDOW_EX_STYLE, WM_CHAR,
    WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ERASEBKGND, WM_HOTKEY,
    WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_NCCREATE, WM_PAINT, WM_POWERBROADCAST, WM_RBUTTONUP, WM_SETCURSOR,
    WM_SETTINGCHANGE, WM_SIZE, WM_SYSCHAR, WM_SYSKEYDOWN, WM_TIMER, WNDCLASSEXW, WS_CAPTION,
    WS_CLIPCHILDREN, WS_EX_TOPMOST, WS_OVERLAPPED, WS_OVERLAPPEDWINDOW, WS_SYSMENU, WS_VISIBLE,
};

use super::hotkey::{HotkeyAction, HotkeyManager};
use super::overlay_host::{read_current_key_modifiers, KeyModifiers};
use super::raii::{as_pcwstr, to_wide_null};
use super::single_instance::activate_window_message_id;
use super::system_events::{enumerate_monitors, is_system_dark_mode};
use super::tray::{
    load_embedded_app_icon, TrayGroupEntry, TrayHost, TrayMenuCommand, WM_TRAY_CALLBACK,
};
use super::uipi::query_windows_version;
use crate::graphics::{Canvas2D, D2dWindowSurface};

/// 后台宿主事件（由 Win32 消息泵转换为纯 Safe 领域事件）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostEvent {
    /// 即将弹出托盘右键菜单（供业务层同步最新贴图计数与状态）
    BeforeTrayMenuOpen,
    /// 点击托盘菜单项
    TrayCommand(TrayMenuCommand),
    /// 双击托盘图标（打开或激活设置窗）
    TrayDoubleClick,
    /// 触发全局热键
    HotkeyTriggered(HotkeyAction),
    /// 检测到第二个 Ergonkit 实例尝试启动，请求激活当前实例
    ActivateExistingInstance,
    /// 系统显示拓扑变化（接入/拔出屏幕或分辨率变化）
    DisplayTopologyChanged,
    /// 系统休眠唤醒事件
    PowerResumed,
    /// 系统浅/深色主题变化
    SystemThemeChanged { is_dark: bool },
}

/// 后台托盘与热键消息宿主回调接口
pub trait HostEventHandler {
    fn on_event(&mut self, ctx: &mut HostRuntimeContext, event: HostEvent);
}

/// 主线程内可克隆共享的宿主控制句柄（供设置窗即时同步全局热键与托盘菜单文案）
///
/// @description 与隐藏宿主窗口运行在同一主 UI 线程，避免跨窗口消息延迟并能同步返回系统热键占用冲突
/// @author Ahxin
/// @date 2026-12-29
#[derive(Clone)]
pub struct HostControlHandle {
    tray: Rc<RefCell<TrayHost>>,
    hotkeys: Rc<RefCell<HotkeyManager>>,
}

impl HostControlHandle {
    pub fn set_tray_paused(&self, paused: bool) {
        self.tray.borrow_mut().set_paused(paused);
    }

    pub fn refresh_tray_locale(&self) {
        self.tray.borrow().refresh_tooltip();
    }

    pub fn set_tray_pin_counts(&self, active_pins: usize, closed_pins: usize) {
        self.tray
            .borrow_mut()
            .set_pin_counts(active_pins, closed_pins);
    }

    pub fn set_tray_groups(&self, groups: Vec<TrayGroupEntry>) {
        self.tray.borrow_mut().set_groups(groups);
    }

    pub fn set_tray_hotkey_labels(&self, capture: String, quick_capture: String, pin: String) {
        self.tray
            .borrow_mut()
            .set_hotkey_labels(capture, quick_capture, pin);
    }

    pub fn bind_hotkey(&self, action: HotkeyAction, spec: HotkeySpec) -> ErgonResult<()> {
        self.hotkeys.borrow_mut().bind(action, spec)
    }

    pub fn unbind_hotkey(&self, action: HotkeyAction) {
        self.hotkeys.borrow_mut().unbind(action);
    }

    pub fn suspend_hotkeys(&self) {
        self.hotkeys.borrow_mut().suspend_all();
    }

    pub fn resume_hotkeys(&self) -> Vec<(HotkeyAction, ErgonError)> {
        self.hotkeys.borrow_mut().resume_all()
    }

    pub fn probe_hotkey_available(
        &self,
        action: HotkeyAction,
        spec: HotkeySpec,
    ) -> ErgonResult<()> {
        self.hotkeys.borrow().probe_os_available(action, spec)
    }
}

/// 暴露给上层业务的安全宿主控制句柄
pub struct HostRuntimeContext {
    hwnd: HWND,
    control: HostControlHandle,
    should_quit: bool,
}

impl HostRuntimeContext {
    /// 获取可存储于 `AppSharedState` 的同步控制句柄
    pub fn control_handle(&self) -> HostControlHandle {
        self.control.clone()
    }

    /// 更新托盘「全局暂停」视觉状态
    pub fn set_tray_paused(&mut self, paused: bool) {
        self.control.set_tray_paused(paused);
    }

    /// 同步活跃桌面贴图数与已关闭（可恢复）贴图数至托盘右键菜单
    pub fn set_tray_pin_counts(&mut self, active_pins: usize, closed_pins: usize) {
        self.control.set_tray_pin_counts(active_pins, closed_pins);
    }

    /// 同步托盘右键菜单分组列表与悬停提示中的当前分组状态
    pub fn set_tray_groups(&mut self, groups: Vec<TrayGroupEntry>) {
        self.control.set_tray_groups(groups);
    }

    /// 同步托盘菜单中的截图快捷键显示文本
    pub fn set_tray_hotkey_labels(&mut self, capture: String, quick_capture: String, pin: String) {
        self.control
            .set_tray_hotkey_labels(capture, quick_capture, pin);
    }

    /// 绑定或更新全局热键
    pub fn bind_hotkey(&mut self, action: HotkeyAction, spec: HotkeySpec) -> ErgonResult<()> {
        self.control.bind_hotkey(action, spec)
    }

    /// 解除指定全局热键
    pub fn unbind_hotkey(&mut self, action: HotkeyAction) {
        self.control.unbind_hotkey(action);
    }

    /// 请求退出主消息循环
    pub fn request_quit(&mut self) {
        self.should_quit = true;
        // SAFETY: 向当前线程消息循环投递退出消息
        unsafe {
            PostQuitMessage(0);
        }
    }

    /// 获取当前宿主句柄的原始整型值（仅用于内部关联父窗）
    pub fn raw_hwnd(&self) -> isize {
        self.hwnd.0 as isize
    }
}

struct HostWindowState<'a> {
    ctx: HostRuntimeContext,
    taskbar_created_msg: u32,
    activate_msg: u32,
    handler: &'a mut dyn HostEventHandler,
}

/// 启动后台隐藏消息窗口、托盘与纯事件驱动 Win32 消息循环（空载 0% CPU）
pub fn run_tray_host_loop(
    initial_paused: bool,
    locale: Rc<RefCell<LocaleCatalog>>,
    on_ready: impl FnOnce(&mut HostRuntimeContext),
    handler: &mut dyn HostEventHandler,
) -> ErgonResult<()> {
    let class_name = to_wide_null("Ergonkit.HiddenHostWindow");
    // SAFETY: 获取当前 EXE 模块句柄并注册隐藏消息宿主窗口类
    let hinstance = unsafe { GetModuleHandleW(None) }
        .map_err(|e| ErgonError::platform("GetModuleHandleW", Some(e.code().0 as u32), e.message()))?;

    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(host_wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: as_pcwstr(&class_name),
        ..Default::default()
    };
    // SAFETY: 注册隐藏宿主窗口类（忽略重复注册）
    unsafe {
        let _ = RegisterClassExW(&wc);
    }

    let title = to_wide_null("ErgonkitHost");
    // SAFETY: 创建不可见顶层消息宿主窗口（非 HWND_MESSAGE，以便接收 TaskbarCreated 与 WM_SETTINGCHANGE 广播）
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            as_pcwstr(&class_name),
            as_pcwstr(&title),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
    }
    .map_err(|e| ErgonError::platform("CreateWindowExW(Host)", Some(e.code().0 as u32), e.message()))?;

    let tray = Rc::new(RefCell::new(TrayHost::create(hwnd, initial_paused, locale)?));
    let hotkeys = Rc::new(RefCell::new(HotkeyManager::new(hwnd)));

    let taskbar_msg_name = to_wide_null("TaskbarCreated");
    // SAFETY: 注册 Explorer 重启广播消息
    let taskbar_created_msg = unsafe { RegisterWindowMessageW(as_pcwstr(&taskbar_msg_name)) };
    let activate_msg = activate_window_message_id();

    let mut state = HostWindowState {
        ctx: HostRuntimeContext {
            hwnd,
            control: HostControlHandle { tray, hotkeys },
            should_quit: false,
        },
        taskbar_created_msg,
        activate_msg,
        handler,
    };

    on_ready(&mut state.ctx);

    let state_ptr = (&mut state as *mut HostWindowState<'_>) as isize;
    // SAFETY: 将宿主状态指针绑定至 GWLP_USERDATA，在消息循环结束后、state 销毁前清零
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr);
    }

    // 纯阻塞事件驱动消息循环（无消息时挂起，空载 CPU 严格 0%）
    let mut msg = MSG::default();
    // SAFETY: 标准 Win32 GetMessageW 事件泵
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).into() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let _ = DestroyWindow(hwnd);
    }

    Ok(())
}

unsafe extern "system" fn host_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: 读取由 run_tray_host_loop 绑定的宿主状态指针
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if ptr == 0 {
        // SAFETY: 尚未绑定状态时走默认窗口过程
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    // SAFETY: ptr 在 run_tray_host_loop 栈帧生命周期内保持有效，且仅在主 UI 线程访问
    let state = unsafe { &mut *(ptr as *mut HostWindowState<'_>) };

    if msg == state.taskbar_created_msg && msg != 0 {
        let _ = state.ctx.control.tray.borrow_mut().add_to_tray();
        return LRESULT(0);
    }
    if msg == state.activate_msg && msg != 0 {
        state
            .handler
            .on_event(&mut state.ctx, HostEvent::ActivateExistingInstance);
        return LRESULT(0);
    }

    match msg {
        WM_TRAY_CALLBACK => {
            let mouse_event = lparam.0 as u32;
            match mouse_event {
                WM_RBUTTONUP => {
                    state
                        .handler
                        .on_event(&mut state.ctx, HostEvent::BeforeTrayMenuOpen);
                    let _ = state.ctx.control.tray.borrow().show_context_menu();
                }
                WM_LBUTTONDBLCLK => {
                    state
                        .handler
                        .on_event(&mut state.ctx, HostEvent::TrayDoubleClick);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let cmd_id = wparam.0 & 0xFFFF;
            if let Some(cmd) = TrayMenuCommand::from_raw(cmd_id) {
                state
                    .handler
                    .on_event(&mut state.ctx, HostEvent::TrayCommand(cmd));
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            if let Some(action) = HotkeyAction::from_id(wparam.0 as i32) {
                state
                    .handler
                    .on_event(&mut state.ctx, HostEvent::HotkeyTriggered(action));
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            state
                .handler
                .on_event(&mut state.ctx, HostEvent::DisplayTopologyChanged);
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            // PBT_APMRESUMEAUTOMATIC (0x12) / PBT_APMRESUMESUSPEND (0x07)
            if wparam.0 == 0x12 || wparam.0 == 0x07 {
                state
                    .handler
                    .on_event(&mut state.ctx, HostEvent::PowerResumed);
            }
            LRESULT(1)
        }
        WM_SETTINGCHANGE => {
            let is_dark = is_system_dark_mode();
            state
                .handler
                .on_event(&mut state.ctx, HostEvent::SystemThemeChanged { is_dark });
            LRESULT(0)
        }
        _ => {
            // SAFETY: 未拦截消息交还系统默认处理
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

/// 原生 Fluent 窗口鼠标指针形态（供客户区悬停交互反馈）
///
/// @description 支持默认箭头、可点击手型与禁用项禁止图标（IDC_NO），在 WM_SETCURSOR 仅作用于客户区
/// @author Ahxin
/// @date 2026-12-29
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WindowCursor {
    #[default]
    Arrow,
    Hand,
    IBeam,
    Forbidden,
}

impl WindowCursor {
    fn resource_id(self) -> PCWSTR {
        match self {
            Self::Arrow => IDC_ARROW,
            Self::Hand => IDC_HAND,
            Self::IBeam => IDC_IBEAM,
            Self::Forbidden => IDC_NO,
        }
    }
}

/// 按需 Fluent 窗口创建选项（支持固定尺寸、隐藏最小/最大化按钮、置顶与初始深浅色覆盖）
///
/// @description 固定窗口尺寸可避免软件 Direct2D 离屏缓冲反复重分配导致的专用内存攀升
/// @author Ahxin
/// @date 2026-12-29
#[derive(Debug, Clone, Copy)]
pub struct FluentWindowOptions {
    pub width_dip: f32,
    pub height_dip: f32,
    pub resizable: bool,
    pub topmost: bool,
    pub initial_dark: Option<bool>,
    pub initial_locale: &'static str,
    pub timer_ms: Option<u32>,
}

/// 纯原生按需 Fluent 窗口渲染与交互回调（供设置窗等使用，完全 Safe）
///
/// @description 窗口存在期间驱动渲染、鼠标交互、指针样式、按需定时刷新与 DPI/主题变更；关闭窗口时立刻释放一切渲染与 HWND 资源
/// @author Ahxin
/// @date 2026-12-29
pub trait FluentWindowDelegate {
    fn on_paint(
        &mut self,
        canvas: &mut dyn Canvas2D,
        width_dip: f32,
        height_dip: f32,
        is_dark: bool,
        mica_active: bool,
    );
    fn on_mouse_move(&mut self, pt: DipPoint) -> bool;
    fn on_mouse_down(&mut self, pt: DipPoint) -> bool;
    fn on_mouse_up(&mut self, pt: DipPoint) -> bool;
    fn on_mouse_wheel(&mut self, delta: i16) -> bool;
    /// 返回当前鼠标所在位置对应的客户区光标形态
    fn cursor(&self) -> WindowCursor {
        WindowCursor::Arrow
    }
    /// 结合系统深浅色状态返回本窗口期望生效的深色标志（供手动浅色/深色主题覆盖系统值）
    fn preferred_dark_mode(&self, system_is_dark: bool) -> bool {
        system_is_dark
    }
    /// 键盘按键事件（含 `WM_SYSKEYDOWN` 以捕获 `Alt+...` / `F10`）；返回 true 表示消费该事件并重绘
    fn on_key_down(&mut self, _vk: u32, _mods: KeyModifiers) -> bool {
        false
    }
    /// 字符输入事件（`WM_CHAR`，供原生内联分组输入框支持中英文与 IME 输入）；返回 true 表示消费并重绘
    fn on_char(&mut self, _ch: char) -> bool {
        false
    }
    /// 窗口失去键盘焦点（供快捷键录制态或下拉菜单自动收起）
    fn on_focus_lost(&mut self) -> bool {
        false
    }
    fn on_timer(&mut self) -> bool;
    fn on_theme_changed(&mut self, is_dark: bool);
    fn on_closed(&mut self);
}

const FLUENT_TIMER_ID: usize = 9001;
const WM_FLUENT_INVALIDATE: u32 = crate::diagnostics::mem_guard::WM_LIGHTWEIGHT_UI_WARM_REPAINT;

/// 按需创建的原生 Win32 + Direct2D 窗口句柄包装
pub struct FluentWindowHandle {
    hwnd: HWND,
}

impl FluentWindowHandle {
    /// 激活并还原已打开的窗口
    pub fn activate(&self) {
        // SAFETY: self.hwnd 为有效存活窗口句柄
        unsafe {
            if IsIconic(self.hwnd).as_bool() {
                let _ = ShowWindow(self.hwnd, SW_RESTORE);
            } else {
                let _ = ShowWindow(self.hwnd, SW_SHOW);
            }
            let _ = SetForegroundWindow(self.hwnd);
        }
    }

    /// 请求窗口重绘
    pub fn request_repaint(&self) {
        // SAFETY: 标记窗口客户区失效触发 WM_PAINT
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// 即时切换窗口沉浸式深/浅色标题栏与内部渲染主题状态（无需重启或等待系统广播）
    pub fn set_dark_titlebar(&self, is_dark: bool) {
        // SAFETY: 在主 UI 线程更新 DWM 暗色标题栏属性与窗口缓存状态
        unsafe {
            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut FluentWindowInner;
            if !ptr.is_null() {
                let state = &mut *ptr;
                state.is_dark = is_dark;
                state.mica_active = apply_dwm_appearance(
                    self.hwnd,
                    is_dark,
                    state.supports_mica,
                    state.supports_rounded,
                );
            }
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// 动态启停窗口定时刷新（离开诊断页时立即 KillTimer 归零后台唤醒）
    pub fn set_timer(&self, interval_ms: Option<u32>) {
        // SAFETY: 在主 UI 线程按需启停单一定时器，避免非诊断页空跑轮询
        unsafe {
            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut FluentWindowInner;
            if !ptr.is_null() {
                let state = &mut *ptr;
                state.timer_ms = interval_ms;
            }
            let _ = KillTimer(Some(self.hwnd), FLUENT_TIMER_ID);
            if let Some(interval) = interval_ms {
                let _ = SetTimer(Some(self.hwnd), FLUENT_TIMER_ID, interval.max(200), None);
            }
        }
    }

    /// 即时更新 Win32 原生窗口标题栏文本（供语言热切换同步刷新标题）
    pub fn set_title(&self, title: &str) {
        let wide = to_wide_null(title);
        // SAFETY: self.hwnd 为有效存活窗口句柄，wide 为 NUL 结尾宽字符串
        unsafe {
            let _ = SetWindowTextW(self.hwnd, as_pcwstr(&wide));
        }
    }

    /// 即时切换 DirectWrite 排版区域并重绘（保障简/繁/日/韩字形各自精准显示）
    pub fn set_text_locale(&self, bcp47: &str) {
        // SAFETY: 在主 UI 线程刷新 Direct2D 文本格式缓存区域并标记重绘
        unsafe {
            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut FluentWindowInner;
            if !ptr.is_null() {
                let state = &mut *ptr;
                if let Some(surface) = state.surface.as_mut() {
                    surface.set_locale(bcp47);
                }
            }
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// 主动关闭窗口（触发 WM_CLOSE → WM_DESTROY → 彻底释放 Direct2D 与显存）
    pub fn close(&self) {
        // SAFETY: 向窗口投递关闭消息走完整清理链路
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

struct FluentWindowInner {
    surface: Option<D2dWindowSurface>,
    delegate: Box<dyn FluentWindowDelegate>,
    dpi: u32,
    is_dark: bool,
    mica_active: bool,
    supports_mica: bool,
    supports_rounded: bool,
    timer_ms: Option<u32>,
    cursor: WindowCursor,
    window_lease: Option<crate::diagnostics::VisibleWindowLease>,
}

/// 创建按需原生 Fluent 窗口（支持固定尺寸/置顶、Win11 圆角与暗色标题栏、PerMonitorV2 DPI）
pub fn create_fluent_window(
    title: &str,
    options: FluentWindowOptions,
    delegate: Box<dyn FluentWindowDelegate>,
) -> ErgonResult<FluentWindowHandle> {
    let class_name = to_wide_null("Ergonkit.FluentWindow");
    // SAFETY: 获取当前进程模块句柄
    let hinstance = unsafe { GetModuleHandleW(None) }
        .map_err(|e| ErgonError::platform("GetModuleHandleW", Some(e.code().0 as u32), e.message()))?;

    let icon = load_embedded_app_icon();
    // SAFETY: 加载标准箭头光标
    let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();

    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(fluent_wnd_proc),
        hInstance: hinstance.into(),
        hIcon: HICON(icon.0),
        hIconSm: HICON(icon.0),
        hCursor: cursor,
        lpszClassName: as_pcwstr(&class_name),
        ..Default::default()
    };
    // SAFETY: 注册 Fluent 窗口类（已注册时静默忽略）
    unsafe {
        let _ = RegisterClassExW(&wc);
    }

    // 居中定位到主屏工作区（兼容多屏与非 100% DPI）
    let monitors = enumerate_monitors();
    let primary = monitors
        .iter()
        .find(|m| m.is_primary)
        .or_else(|| monitors.first());
    let init_dpi = primary.map_or(STANDARD_DPI, |m| m.dpi);
    let phys_w = dip_to_physical(options.width_dip, init_dpi).max(320) as u32;
    let phys_h = dip_to_physical(options.height_dip, init_dpi).max(320) as u32;
    let (x, y) = if let Some(m) = primary {
        let centered = m.work_area.center_rect(PhysicalSize::new(phys_w, phys_h));
        (centered.left, centered.top)
    } else {
        (CW_USEDEFAULT, CW_USEDEFAULT)
    };

    let os_info = query_windows_version();
    let is_dark = options.initial_dark.unwrap_or_else(is_system_dark_mode);
    let inner = Box::new(FluentWindowInner {
        surface: None,
        delegate,
        dpi: init_dpi,
        is_dark,
        mica_active: false,
        supports_mica: os_info.supports_mica(),
        supports_rounded: os_info.supports_rounded_corners(),
        timer_ms: options.timer_ms,
        cursor: WindowCursor::Arrow,
        window_lease: Some(crate::diagnostics::VisibleWindowLease::acquire()),
    });
    let inner_ptr = Box::into_raw(inner);

    let style = if options.resizable {
        WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN | WS_VISIBLE
    } else {
        // 固定尺寸模式：仅保留标题栏与关闭按钮，彻底移除最小化/最大化与拖拽缩放边框
        WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN | WS_VISIBLE
    };
    let ex_style = if options.topmost {
        WS_EX_TOPMOST
    } else {
        WINDOW_EX_STYLE(0)
    };

    let wtitle = to_wide_null(title);
    // SAFETY: 将 Box::into_raw 传入 CreateWindowExW，在 WM_NCCREATE 绑定并在 WM_DESTROY 精确回收
    let created = unsafe {
        CreateWindowExW(
            ex_style,
            as_pcwstr(&class_name),
            as_pcwstr(&wtitle),
            style,
            x,
            y,
            phys_w as i32,
            phys_h as i32,
            None,
            None,
            Some(hinstance.into()),
            Some(inner_ptr.cast::<c_void>()),
        )
    };

    let hwnd = match created {
        Ok(h) => h,
        Err(e) => {
            // SAFETY: 创建失败时 WM_DESTROY 不会执行，此处立刻回收 inner_ptr 防内存泄露
            unsafe {
                let _ = Box::from_raw(inner_ptr);
            }
            return Err(ErgonError::platform(
                "CreateWindowExW(FluentWindow)",
                Some(e.code().0 as u32),
                e.message(),
            ));
        }
    };

    // 应用 Win11 Mica、暗色标题栏与系统圆角，并创建按需 Direct2D/DComp 渲染表面
    // SAFETY: hwnd 创建成功后 inner_ptr 已存入 GWLP_USERDATA 且处于当前主 UI 线程
    unsafe {
        let state = &mut *inner_ptr;
        let actual_dpi = GetDpiForWindow(hwnd);
        if actual_dpi > 0 {
            state.dpi = actual_dpi;
        }
        state.mica_active = apply_dwm_appearance(
            hwnd,
            state.is_dark,
            state.supports_mica,
            state.supports_rounded,
        );

        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let cw = (rc.right - rc.left).max(1) as u32;
        let ch = (rc.bottom - rc.top).max(1) as u32;
        if let Ok(mut surface) = D2dWindowSurface::create(hwnd, cw, ch, state.dpi) {
            surface.set_locale(options.initial_locale);
            state.surface = Some(surface);
        }

        if let Some(interval) = state.timer_ms {
            let _ = SetTimer(Some(hwnd), FLUENT_TIMER_ID, interval.max(200), None);
        }

        crate::diagnostics::mem_guard::register_lightweight_ui_hwnd(hwnd.0 as isize);

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }

    Ok(FluentWindowHandle { hwnd })
}

fn apply_dwm_appearance(
    hwnd: HWND,
    is_dark: bool,
    _supports_mica: bool,
    supports_rounded: bool,
) -> bool {
    let dark_val: i32 = if is_dark { 1 } else { 0 };
    // SAFETY: 设置沉浸暗色标题栏属性（Win10 20H1+ / Win11）
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark_val as *const i32).cast::<c_void>(),
            size_of::<i32>() as u32,
        );
    }

    if supports_rounded {
        let corner = DWMWCP_ROUND.0;
        // SAFETY: 启用 Windows 11 原生圆角边框
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&corner as *const i32).cast::<c_void>(),
                size_of::<i32>() as u32,
            );
        }
    }

    // 轻量设置窗采用纯软件 Direct2D 不透明现代 Fluent 表面（免加载 D3D11/DXGI 显卡驱动，避免失焦 Mica 发灰）
    false
}

unsafe extern "system" fn fluent_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        // SAFETY: WM_NCCREATE 时 lparam 指向 CREATESTRUCTW，取出 lpCreateParams 并写入 GWLP_USERDATA
        let cs = unsafe { &*(lparam.0 as *const windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW) };
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        }
        return LRESULT(1);
    }

    // SAFETY: 读取窗口关联状态指针
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut FluentWindowInner;
    if ptr.is_null() {
        // SAFETY: 无状态指针时交由系统默认处理
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    if msg == WM_DESTROY {
        // SAFETY: 先注销轻量 UI 句柄、清零 GWLP_USERDATA、停止定时器，释放表面与租约后再触发静默工作集修剪与 on_closed
        unsafe {
            crate::diagnostics::mem_guard::unregister_lightweight_ui_hwnd(hwnd.0 as isize);
            let _ = KillTimer(Some(hwnd), FLUENT_TIMER_ID);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let mut boxed = Box::from_raw(ptr);
            // 先释放软件 D2D 表面与窗口租约；仅当进程再无其它活跃可见窗时执行单次静默工作集修剪，随后回调 on_closed 采样
            boxed.surface = None;
            boxed.window_lease = None;
            let _ = crate::diagnostics::trim_working_set_if_idle();
            boxed.delegate.on_closed();
        }
        return LRESULT(0);
    }

    // SAFETY: ptr 非空且尚未执行 WM_DESTROY，仅在主 UI 线程访问
    let state = unsafe { &mut *ptr };

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_SIZE => {
            let w = (lparam.0 & 0xFFFF) as u32;
            let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
            if w > 0 && h > 0 {
                if let Some(surface) = state.surface.as_mut() {
                    let _ = surface.resize(w, h, state.dpi);
                }
                // SAFETY: 尺寸变化后请求重绘
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            if new_dpi > 0 {
                state.dpi = new_dpi;
            }
            if lparam.0 != 0 {
                // SAFETY: WM_DPICHANGED 的 lparam 为系统建议的新物理窗口矩形
                let suggested = unsafe { &*(lparam.0 as *const RECT) };
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        suggested.left,
                        suggested.top,
                        suggested.right - suggested.left,
                        suggested.bottom - suggested.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            let sys_dark = is_system_dark_mode();
            state.delegate.on_theme_changed(sys_dark);
            let effective_dark = state.delegate.preferred_dark_mode(sys_dark);
            if effective_dark != state.is_dark {
                state.is_dark = effective_dark;
                state.mica_active = apply_dwm_appearance(
                    hwnd,
                    state.is_dark,
                    state.supports_mica,
                    state.supports_rounded,
                );
                // SAFETY: 主题切换后立即重绘
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let hit_code = (lparam.0 & 0xFFFF) as u32;
            if hit_code == HTCLIENT {
                // SAFETY: 客户区内应用当前控件语义光标（默认箭头 / 可点击手型 / 禁用禁止符）
                unsafe {
                    if let Ok(cur) = LoadCursorW(None, state.cursor.resource_id()) {
                        SetCursor(Some(cur));
                    }
                }
                return LRESULT(1);
            }
            if hit_code == HTCLOSE {
                // SAFETY: 悬停原生标题栏关闭按钮时切换为 pointer（IDC_HAND）手型光标
                unsafe {
                    if let Ok(cur) = LoadCursorW(None, IDC_HAND) {
                        SetCursor(Some(cur));
                    }
                }
                return LRESULT(1);
            }
            // SAFETY: 其余非客户区保持 Windows 默认光标行为
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_TIMER if wparam.0 == FLUENT_TIMER_ID => {
            if state.delegate.on_timer() {
                // SAFETY: 定时数据刷新后请求重绘
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let pt = lparam_to_dip_point(lparam, state.dpi);
            let dirty = state.delegate.on_mouse_move(pt);
            let next_cur = state.delegate.cursor();
            if next_cur != state.cursor {
                state.cursor = next_cur;
                // SAFETY: 悬停控件变化时即时刷新鼠标指针形态（含禁用项 IDC_NO）
                unsafe {
                    if let Ok(cur) = LoadCursorW(None, state.cursor.resource_id()) {
                        SetCursor(Some(cur));
                    }
                }
            }
            if dirty {
                // SAFETY: 悬停态或滚动条拖拽触发重绘
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            // SAFETY: 左键按下时短暂捕获鼠标，保障滚动条滑块拖拽不脱手
            unsafe {
                let _ = SetCapture(hwnd);
            }
            let pt = lparam_to_dip_point(lparam, state.dpi);
            if state.delegate.on_mouse_down(pt) {
                // SAFETY: 按压态变化触发重绘
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            // SAFETY: 左键抬起释放鼠标捕获
            unsafe {
                let _ = ReleaseCapture();
            }
            let pt = lparam_to_dip_point(lparam, state.dpi);
            let dirty = state.delegate.on_mouse_up(pt);
            let next_cur = state.delegate.cursor();
            if next_cur != state.cursor {
                state.cursor = next_cur;
                // SAFETY: 点击状态变化后同步刷新光标形态
                unsafe {
                    if let Ok(cur) = LoadCursorW(None, state.cursor.resource_id()) {
                        SetCursor(Some(cur));
                    }
                }
            }
            if dirty {
                // SAFETY: 点击触发状态变更后重绘
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
            if state.delegate.on_mouse_wheel(delta) {
                // SAFETY: 滚动偏移变更后重绘
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = (wparam.0 & 0xFFFF) as u32;
            let mods = read_current_key_modifiers();
            if state.delegate.on_key_down(vk, mods) {
                // SAFETY: 已消费按键（如快捷键录制）触发重绘，同时拦截 Alt 组合键避免系统菜单蜂鸣
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }
            // SAFETY: 未消费的系统键（如 Alt+F4 关窗）交还系统默认处理
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CHAR => {
            if let Some(ch) = char::from_u32(wparam.0 as u32) {
                if state.delegate.on_char(ch) {
                    // SAFETY: 内联文本输入更新后立即重绘
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    return LRESULT(0);
                }
            }
            LRESULT(0)
        }
        WM_SYSCHAR => LRESULT(0),
        WM_KILLFOCUS => {
            if state.delegate.on_focus_lost() {
                // SAFETY: 失焦退出录制态后刷新按钮外观
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_FLUENT_INVALIDATE => {
            // SAFETY: 响应异步重绘通知
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: BeginPaint / EndPaint 严格配对清除脏区
            unsafe {
                let _ = BeginPaint(hwnd, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let scale = ergonkit_core::common::dpi_scale(state.dpi);
                let w_dip = (rc.right - rc.left).max(1) as f32 / scale;
                let h_dip = (rc.bottom - rc.top).max(1) as f32 / scale;

                let is_dark = state.is_dark;
                let mica_active = state.mica_active;
                if let Some(surface) = state.surface.as_mut() {
                    let _ = surface.render_frame(|canvas| {
                        state
                            .delegate
                            .on_paint(canvas, w_dip, h_dip, is_dark, mica_active);
                    });
                }
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            // SAFETY: 立即销毁窗口以彻底释放 HWND 与渲染资源
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        _ => {
            // SAFETY: 默认消息转发
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

fn lparam_to_dip_point(lparam: LPARAM, dpi: u32) -> DipPoint {
    let x = (lparam.0 & 0xFFFF) as i16 as f32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    let scale = ergonkit_core::common::dpi_scale(dpi);
    DipPoint::new(x / scale, y / scale)
}
