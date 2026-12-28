//! 无边框置顶桌面贴图（Pin）原生窗口宿主
//!
//! @description 为每张桌面贴图创建独立轻量的 WS_POPUP | WS_EX_TOPMOST | WS_EX_LAYERED 无边框窗口，
//!              原生支持拖拽、滚轮无级缩放（10%–500%）、Ctrl+滚轮调透明度（20%–100%）、鼠标穿透切换、双击/ESC 关闭与右键快捷菜单
//! @author Ahxin
//! @date 2026-12-28

use std::ffi::c_void;
use std::mem::size_of;

use ergonkit_core::common::{
    Clock, ErgonError, ErgonResult, PhysicalPoint, PhysicalSize,
};
use ergonkit_core::screenshot::{BgraImage, PinTransformState};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1SolidColorBrush,
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
    D2D1_BITMAP_PROPERTIES, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_HWND_RENDER_TARGET_PROPERTIES,
    D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect,
    GetCursorPos, GetWindowLongPtrW, GetWindowLongW, LoadCursorW, PostMessageW, RegisterClassExW,
    SetForegroundWindow, SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowLongW,
    SetWindowPos, ShowWindow, TrackPopupMenu, CS_DBLCLKS, GWL_EXSTYLE, GWLP_USERDATA, IDC_SIZEALL,
    LWA_ALPHA, MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_SHOWNOACTIVATE, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
    TPM_RIGHTBUTTON, WHEEL_DELTA, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCREATE,
    WM_NULL, WM_PAINT, WM_RBUTTONUP, WM_SIZE, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP, WS_VISIBLE,
};

use super::clock::SystemClock;
use super::raii::{as_pcwstr, to_wide_null, OwnedMenu};
use crate::graphics::{prompt_and_save_png, write_image_to_clipboard};

const CMD_PIN_COPY: usize = 3101;
const CMD_PIN_SAVE: usize = 3102;
const CMD_PIN_RESET_100: usize = 3103;
const CMD_PIN_OPACITY_100: usize = 3104;
const CMD_PIN_OPACITY_80: usize = 3105;
const CMD_PIN_OPACITY_50: usize = 3106;
const CMD_PIN_OPACITY_30: usize = 3107;
const CMD_PIN_CLICK_THROUGH: usize = 3108;
const CMD_PIN_CLOSE: usize = 3109;
const CMD_PIN_CLOSE_ALL: usize = 3110;

/// 贴图窗口状态变更通知回调（供 PinWindowManager 统计活跃数与穿透数）
pub trait PinLifecycleListener {
    fn on_click_through_changed(&mut self, pin_id: u64, click_through: bool);
    fn on_request_close_all(&mut self);
    fn on_pin_destroyed(&mut self, pin_id: u64);
}

/// 存活桌面贴图句柄包装
#[derive(Clone, Copy, Debug)]
pub struct PinWindowHandle {
    pub id: u64,
    hwnd: HWND,
}

impl PinWindowHandle {
    /// 动态开启或解除该贴图的鼠标穿透（`WS_EX_TRANSPARENT`）
    pub fn set_click_through(self, enabled: bool) {
        // SAFETY: 修改当前贴图窗扩展样式并通知窗口管理器刷新命中策略
        unsafe {
            let cur = GetWindowLongW(self.hwnd, GWL_EXSTYLE) as u32;
            let next = if enabled {
                cur | WS_EX_TRANSPARENT.0
            } else {
                cur & !WS_EX_TRANSPARENT.0
            };
            let _ = SetWindowLongW(self.hwnd, GWL_EXSTYLE, next as i32);
            let _ = SetWindowPos(
                self.hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );

            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut PinWindowInner;
            if !ptr.is_null() {
                (*ptr).transform.click_through = enabled;
            }
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// 异步关闭销毁该贴图窗口
    pub fn close(self) {
        // SAFETY: 投递 WM_CLOSE 走完整销毁回收链路
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

struct PinWindowInner {
    pin_id: u64,
    image: BgraImage,
    transform: PinTransformState,
    dragging_anchor: Option<(POINT, PhysicalPoint)>,
    _factory: Option<ID2D1Factory>,
    rt: Option<ID2D1HwndRenderTarget>,
    brush: Option<ID2D1SolidColorBrush>,
    bitmap: Option<ID2D1Bitmap>,
    listener: Box<dyn PinLifecycleListener>,
}

/// 创建无边框置顶桌面悬浮贴图窗口
pub fn create_pin_window(
    pin_id: u64,
    image: BgraImage,
    origin: PhysicalPoint,
    listener: Box<dyn PinLifecycleListener>,
) -> ErgonResult<PinWindowHandle> {
    let class_name = to_wide_null("Ergonkit.DesktopPinWindow");
    // SAFETY: 获取当前 EXE 模块句柄
    let hinstance = unsafe { GetModuleHandleW(None) }
        .map_err(|e| ErgonError::platform("GetModuleHandleW", Some(e.code().0 as u32), e.message()))?;

    // SAFETY: 加载四向移动光标直观提示可拖拽
    let move_cursor = unsafe { LoadCursorW(None, IDC_SIZEALL) }.unwrap_or_default();
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_DBLCLKS,
        lpfnWndProc: Some(pin_wnd_proc),
        hInstance: hinstance.into(),
        hCursor: move_cursor,
        lpszClassName: as_pcwstr(&class_name),
        ..Default::default()
    };
    // SAFETY: 注册贴图窗口类
    unsafe {
        let _ = RegisterClassExW(&wc);
    }

    let transform = PinTransformState::new(
        origin,
        PhysicalSize::new(image.width, image.height),
    );
    let sz = transform.current_size();

    let inner = Box::new(PinWindowInner {
        pin_id,
        image,
        transform,
        dragging_anchor: None,
        _factory: None,
        rt: None,
        brush: None,
        bitmap: None,
        listener,
    });
    let inner_ptr = Box::into_raw(inner);

    let wtitle = to_wide_null("ErgonkitPin");
    // SAFETY: 创建无边框置顶分层工具窗（不抢占任务栏图标）
    let created = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            as_pcwstr(&class_name),
            as_pcwstr(&wtitle),
            WS_POPUP | WS_VISIBLE,
            origin.x,
            origin.y,
            sz.width as i32,
            sz.height as i32,
            None,
            None,
            Some(hinstance.into()),
            Some(inner_ptr.cast::<c_void>()),
        )
    };

    let hwnd = match created {
        Ok(h) => h,
        Err(e) => {
            // SAFETY: 创建失败立即回收内存
            unsafe {
                let _ = Box::from_raw(inner_ptr);
            }
            return Err(ErgonError::platform(
                "CreateWindowExW(Pin)",
                Some(e.code().0 as u32),
                e.message(),
            ));
        }
    };

    let init_res: ErgonResult<()> = (|| {
        // SAFETY: 设置初始 100% 不透明度并上传贴图单张位图到轻量软件 Direct2D 目标
        unsafe {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
            let state = &mut *inner_ptr;

            let factory: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                    .map_err(|e| ErgonError::Graphics(format!("Pin D2D 工厂失败: {e}")))?;

            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: Default::default(),
                minLevel: Default::default(),
            };
            let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd,
                pixelSize: D2D_SIZE_U {
                    width: sz.width,
                    height: sz.height,
                },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            let rt = factory
                .CreateHwndRenderTarget(&rt_props, &hwnd_props)
                .map_err(|e| ErgonError::Graphics(format!("Pin RenderTarget 失败: {e}")))?;

            let brush = rt
                .CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        r: 0.30,
                        g: 0.76,
                        b: 1.0,
                        a: 0.9,
                    },
                    None,
                )
                .map_err(|e| ErgonError::Graphics(format!("Pin Brush 失败: {e}")))?;

            let bmp_props = D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 96.0,
                dpiY: 96.0,
            };
            let bmp = rt
                .CreateBitmap(
                    D2D_SIZE_U {
                        width: state.image.width,
                        height: state.image.height,
                    },
                    Some(state.image.pixels.as_ptr().cast::<c_void>()),
                    state.image.stride(),
                    &bmp_props,
                )
                .map_err(|e| ErgonError::Graphics(format!("Pin Bitmap 失败: {e}")))?;

            state._factory = Some(factory);
            state.rt = Some(rt);
            state.brush = Some(brush);
            state.bitmap = Some(bmp);

            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        Ok(())
    })();

    if let Err(e) = init_res {
        // SAFETY: 初始化异常时销毁贴图窗口
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return Err(e);
    }

    Ok(PinWindowHandle { id: pin_id, hwnd })
}

unsafe extern "system" fn pin_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        // SAFETY: 存入状态指针
        let cs = unsafe {
            &*(lparam.0 as *const windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW)
        };
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        }
        return LRESULT(1);
    }

    // SAFETY: 读取状态指针
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut PinWindowInner;
    if ptr.is_null() {
        // SAFETY: 默认消息处理
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    if msg == WM_DESTROY {
        // SAFETY: 先解绑指针、彻底释放贴图位图与渲染器，再通知管理器更新活跃列表
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let mut boxed = Box::from_raw(ptr);
            let pid = boxed.pin_id;
            boxed.bitmap = None;
            boxed.brush = None;
            boxed.rt = None;
            boxed._factory = None;
            boxed.image.pixels.clear();
            boxed.image.pixels.shrink_to_fit();
            boxed.listener.on_pin_destroyed(pid);
        }
        return LRESULT(0);
    }

    // SAFETY: 单线程有效借用
    let state = unsafe { &mut *ptr };

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_SIZE => {
            let w = ((lparam.0 & 0xFFFF) as u32).max(1);
            let h = (((lparam.0 >> 16) & 0xFFFF) as u32).max(1);
            if let Some(rt) = state.rt.as_ref() {
                // SAFETY: 同步调整贴图渲染缓冲尺寸
                unsafe {
                    let _ = rt.Resize(&D2D_SIZE_U {
                        width: w,
                        height: h,
                    });
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let mut pt = POINT::default();
            // SAFETY: 捕获鼠标并记录屏幕拖拽起始锚点
            unsafe {
                let _ = SetForegroundWindow(hwnd);
                let _ = SetCapture(hwnd);
                let _ = GetCursorPos(&mut pt);
            }
            state.dragging_anchor = Some((pt, state.transform.origin));
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if let Some((start_cursor, start_origin)) = state.dragging_anchor {
                let mut cur = POINT::default();
                // SAFETY: 按屏幕绝对位移丝滑移动无边框贴图窗
                unsafe {
                    if GetCursorPos(&mut cur).is_ok() {
                        let nx = start_origin.x + (cur.x - start_cursor.x);
                        let ny = start_origin.y + (cur.y - start_cursor.y);
                        state.transform.origin = PhysicalPoint::new(nx, ny);
                        let _ = SetWindowPos(
                            hwnd,
                            None,
                            nx,
                            ny,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if state.dragging_anchor.take().is_some() {
                // SAFETY: 释放拖拽捕获
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            // 双击贴图直接关闭（与已确认产品决策一致）
            // SAFETY: 销毁当前贴图窗口
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            show_pin_context_menu(hwnd, state);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let raw_delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
            let steps = (i32::from(raw_delta) / (WHEEL_DELTA as i32)).clamp(-5, 5);
            let step_val = if steps == 0 {
                if raw_delta > 0 { 1 } else { -1 }
            } else {
                steps
            };

            // SAFETY: 检查是否按住 Ctrl（Ctrl+滚轮调透明度，普通滚轮无级缩放）
            let ctrl_down = unsafe { (GetKeyState(i32::from(VK_CONTROL.0)) as u16 & 0x8000) != 0 };
            if ctrl_down {
                if state.transform.adjust_opacity(step_val) {
                    apply_pin_opacity(hwnd, state);
                }
            } else {
                let mut cur = POINT::default();
                // SAFETY: 围绕鼠标当前屏幕位置无漂移缩放
                unsafe {
                    let _ = GetCursorPos(&mut cur);
                }
                if state
                    .transform
                    .zoom_around(step_val, PhysicalPoint::new(cur.x, cur.y))
                {
                    apply_pin_geometry(hwnd, state);
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = (wparam.0 & 0xFFFF) as u16;
            // SAFETY: 检测 Ctrl 修饰键支持 Ctrl+C 复制与 Ctrl+S 存盘
            let ctrl_down = unsafe { (GetKeyState(i32::from(VK_CONTROL.0)) as u16 & 0x8000) != 0 };
            if vk == VK_ESCAPE.0 {
                // SAFETY: ESC 快速关闭贴图
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            } else if ctrl_down && vk == 0x43 {
                let _ = write_image_to_clipboard(Some(hwnd), &state.image);
            } else if ctrl_down && vk == 0x53 {
                save_pin_image(hwnd, &state.image);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let cmd = wparam.0 & 0xFFFF;
            handle_pin_menu_command(hwnd, state, cmd);
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: 绘制缩放后的高清贴图与精致高对比度双层细边框（防纯白/纯黑贴图融进同色背景）
            unsafe {
                let _ = BeginPaint(hwnd, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let w = (rc.right - rc.left).max(1) as f32;
                let h = (rc.bottom - rc.top).max(1) as f32;

                if let (Some(rt), Some(brush), Some(bmp)) = (
                    state.rt.as_ref(),
                    state.brush.as_ref(),
                    state.bitmap.as_ref(),
                ) {
                    rt.BeginDraw();
                    let dst = D2D_RECT_F {
                        left: 0.0,
                        top: 0.0,
                        right: w,
                        bottom: h,
                    };
                    let interp = if state.transform.scale_percent >= 200
                        && state.transform.scale_percent.is_multiple_of(100)
                    {
                        D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR
                    } else {
                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR
                    };
                    rt.DrawBitmap(bmp, Some(&dst), 1.0, interp, None);

                    // 外圈深色 1px 描边 + 内圈主题蓝微光细线
                    brush.SetColor(&D2D1_COLOR_F {
                        r: 0.08,
                        g: 0.09,
                        b: 0.11,
                        a: 0.85,
                    });
                    rt.DrawRectangle(
                        &D2D_RECT_F {
                            left: 0.5,
                            top: 0.5,
                            right: w - 0.5,
                            bottom: h - 0.5,
                        },
                        brush,
                        1.0,
                        None,
                    );
                    brush.SetColor(&D2D1_COLOR_F {
                        r: 0.30,
                        g: 0.76,
                        b: 1.0,
                        a: if state.transform.click_through { 0.45 } else { 0.80 },
                    });
                    rt.DrawRectangle(
                        &D2D_RECT_F {
                            left: 1.5,
                            top: 1.5,
                            right: (w - 1.5).max(1.5),
                            bottom: (h - 1.5).max(1.5),
                        },
                        brush,
                        1.0,
                        None,
                    );
                    let _ = rt.EndDraw(None, None);
                }
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            // SAFETY: 销毁贴图窗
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

fn apply_pin_geometry(hwnd: HWND, state: &mut PinWindowInner) {
    let sz = state.transform.current_size();
    let orig = state.transform.origin;
    // SAFETY: 同步移动并缩放贴图窗口，触发重绘
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            orig.x,
            orig.y,
            sz.width as i32,
            sz.height as i32,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn apply_pin_opacity(hwnd: HWND, state: &PinWindowInner) {
    let alpha = state.transform.layered_alpha_u8();
    // SAFETY: 硬件级分层窗口 Alpha 调整，零重绘开销
    unsafe {
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
    }
}

fn save_pin_image(hwnd: HWND, image: &BgraImage) {
    let stamp = SystemClock::new().local_datetime().format_file_stamp();
    let default_name = format!("Ergonkit_Pin_{stamp}.png");
    let _ = prompt_and_save_png(Some(hwnd), &default_name, image);
}

fn show_pin_context_menu(hwnd: HWND, state: &PinWindowInner) {
    // SAFETY: 创建临时右键快捷菜单，由 OwnedMenu 自动销毁
    let Ok(raw_menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };
    let Some(menu) = OwnedMenu::new(raw_menu) else {
        return;
    };

    append_item(&menu, MF_STRING, CMD_PIN_COPY, "复制图像 (Ctrl+C)");
    append_item(&menu, MF_STRING, CMD_PIN_SAVE, "另存为 PNG... (Ctrl+S)");
    append_sep(&menu);

    let zoom_label = format!("重置 100% 原始尺寸（当前 {}%）", state.transform.scale_percent);
    append_item(&menu, MF_STRING, CMD_PIN_RESET_100, &zoom_label);

    for (pct, cmd) in [
        (100u8, CMD_PIN_OPACITY_100),
        (80, CMD_PIN_OPACITY_80),
        (50, CMD_PIN_OPACITY_50),
        (30, CMD_PIN_OPACITY_30),
    ] {
        let flag = MF_STRING
            | if state.transform.opacity_percent == pct {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            };
        append_item(&menu, flag, cmd, &format!("不透明度 {pct}%"));
    }

    append_sep(&menu);
    let ct_flag = MF_STRING
        | if state.transform.click_through {
            MF_CHECKED
        } else {
            MF_UNCHECKED
        };
    append_item(
        &menu,
        ct_flag,
        CMD_PIN_CLICK_THROUGH,
        "开启鼠标穿透（可从托盘菜单恢复）",
    );
    append_sep(&menu);
    append_item(&menu, MF_STRING, CMD_PIN_CLOSE, "关闭贴图 (双击 / Esc)");
    append_item(&menu, MF_STRING, CMD_PIN_CLOSE_ALL, "关闭全部桌面贴图");

    let mut pt = POINT::default();
    // SAFETY: 在光标处弹出贴图操作菜单
    unsafe {
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenu(
            menu.raw(),
            TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
    }
}

fn handle_pin_menu_command(hwnd: HWND, state: &mut PinWindowInner, cmd: usize) {
    match cmd {
        CMD_PIN_COPY => {
            let _ = write_image_to_clipboard(Some(hwnd), &state.image);
        }
        CMD_PIN_SAVE => {
            save_pin_image(hwnd, &state.image);
        }
        CMD_PIN_RESET_100 => {
            if state.transform.reset_scale_100() {
                apply_pin_geometry(hwnd, state);
            }
        }
        CMD_PIN_OPACITY_100 => {
            if state.transform.set_opacity(100) {
                apply_pin_opacity(hwnd, state);
            }
        }
        CMD_PIN_OPACITY_80 => {
            if state.transform.set_opacity(80) {
                apply_pin_opacity(hwnd, state);
            }
        }
        CMD_PIN_OPACITY_50 => {
            if state.transform.set_opacity(50) {
                apply_pin_opacity(hwnd, state);
            }
        }
        CMD_PIN_OPACITY_30 => {
            if state.transform.set_opacity(30) {
                apply_pin_opacity(hwnd, state);
            }
        }
        CMD_PIN_CLICK_THROUGH => {
            let next = !state.transform.click_through;
            let handle = PinWindowHandle {
                id: state.pin_id,
                hwnd,
            };
            handle.set_click_through(next);
            state.listener.on_click_through_changed(state.pin_id, next);
        }
        CMD_PIN_CLOSE => {
            // SAFETY: 关闭当前贴图
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        CMD_PIN_CLOSE_ALL => {
            state.listener.on_request_close_all();
        }
        _ => {}
    }
}

fn append_item(
    menu: &OwnedMenu,
    flags: windows::Win32::UI::WindowsAndMessaging::MENU_ITEM_FLAGS,
    id: usize,
    label: &str,
) {
    let w = to_wide_null(label);
    // SAFETY: menu 为有效弹出菜单句柄
    unsafe {
        let _ = AppendMenuW(menu.raw(), flags, id, as_pcwstr(&w));
    }
}

fn append_sep(menu: &OwnedMenu) {
    // SAFETY: 添加菜单分隔线
    unsafe {
        let _ = AppendMenuW(menu.raw(), MF_SEPARATOR, 0, PCWSTR::null());
    }
}
