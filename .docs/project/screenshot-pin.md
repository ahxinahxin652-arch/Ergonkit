# 极速截图、轻量标注与桌面贴图域（Screenshot & Pin）

## 业务职责与边界

- **负责**：全虚拟桌面极速抓屏（`< 1 ms` HDR 只读探测 + HDR 下 DXGI Desktop Duplication 色调映射 + SDR 下零黑屏极速 GDI `BitBlt`）、**普通截图 / 快速截图**双模式冻结遮罩、窗口与 UI 控件智能边界吸附、截图与贴图共享的 7 类轻量矢量/马赛克标注与撤销重做、剪贴板双格式直发（`CF_DIBV5` + `PNG`）、本地快速存盘，以及无边框置顶桌面贴图（左上角锚点丝滑缩放、纯百分比缩放 HUD、硬件优先 `LINEAR` 平滑采样、动态透明度、轮廓边框开关、四分区二级右键菜单、关闭暂存恢复/彻底销毁与右键「工具栏」悬浮标注编辑）的全生命周期管理。
- **不负责**：全局热键底层注册（`win32-hooks-system`）、鼠标手势轨迹识别（`mouse-gesture`）与全局设置窗宿主（`settings-ui-diagnostics`）。

## 关键入口与核心数据模型

- **纯逻辑层（`crates/ergonkit-core/src/screenshot/`）**：
  - `mod.rs`：`CaptureMode`（`Normal` 普通截图 / `Quick` 快速截图）
  - `selection.rs`：`SelectionModel`（选区拖拽、四角优先 + 四边整边拖拽缩放、`is_resizing` 拖柄联动放大镜标志、`Space` 框选平移、键盘微调 1px、`WindowSnapNode` 严格 Z-Order 遮挡优先吸附、`refine_window_frame_bounds` 1–16px 外沿/阴影收紧与 `is_visually_coherent_subrect` 冻结底图四边梯度视觉一致性校验、多屏边界钳位）
  - `annotation.rs`：`AnnotationTool`、`AnnotationItem`（`Rect` / `Ellipse` / `Arrow` / `Freehand` / `Mosaic` / `StepBadge` / `Text`）与 `UndoRedoStack`
  - `compact_image.rs`：`CompactBgraImage`（纯 Rust 零依赖 QOI 无损极速编解码，默认分组活跃贴图上传 GPU 后立即释放 8–15 MB 原始 CPU 像素仅保留 ~0.4–1.2 MB 压缩流，暂存队列零重编码复用并实施 12 条 / 16 MB 有界 FIFO 淘汰）
  - `pin_group.rs`：`PinGroupRegistry` / `PinGroupManifest` / `PinGroupItem` / `format_gallery_hud_label`（内置默认分组不落盘 + 首次初始化 5 个预设持久化分组 + 最多 20 个自定义分组的纯逻辑元数据注册表、Plan B 画册循环游标、跨组迁移、手工删图死链清理与按贴图视口宽度自适应降级的防溢出画册 HUD 格式化）
  - `editor.rs`：`AnnotationEditor`（截图遮罩与桌面贴图共享的标注状态机、文字输入与单调递增 `mosaic_revision` 缓存版本号）
  - `toolbar_model.rs`：`ToolbarMode`（`Screenshot` / `PinEdit`）、`ToolbarAction`（含 5 语种悬浮提示 `tooltip_key`）、`ToolbarSizeSliderSpec`（极简无数字连续 20 档大小滑块，支持拖拽滑动、实时比例配色预览点与左右方向键逐级微调；马赛克半径 `5–50 px` 随网格块自适配）与 `ToolbarLayout`（Snipaste 风格紧凑 `30×28 DIP` 统一纯白图标分组排布、防出屏翻转、零裁切透明悬浮提示带 `tooltip_band_local` 与悬停/点击分离命中测试）
  - `pin_state.rs`：`PinTransformState`（固定 ±10% 步长、10%–500% 范围、左上角绝对锚点即时缩放、多屏含负坐标与异形空洞防出屏自动归位至当前屏工作区左上角、`show_border` 外围阴影轮廓开关、透明度 `20%–100%`）、`compute_pin_viewport`（常规与单屏 100% 全屏贴图直通恒定尺寸零拖动重绘，仅当逻辑尺寸超越最大单屏时与在线多屏求交集封顶显存）、`compute_pin_canvas_insets` / `compute_pin_shadow_insets`（方案 A：固定外围 `14/12/14/16px` 透明画布留白与轮廓开关解耦，切换轮廓零 `SetWindowPos`/零 `ResizeBuffers` 彻底消灭单帧位移闪动）、`PinKeyMoveState` & `clamp_pin_move_to_monitors`（截屏与贴图统一共享：方向键点按 `1px` / `Shift` `10px`、360ms 防误触死区 + 1100ms 平缓二次曲线加速 `45 → 650 px/s` 匀速巡航、`f32` 紧凑亚像素累加器、8 方向归一化与基于多屏并集面积的 0px 严丝合缝贴边/异形空洞拦截/贴墙滑行）与 `ZoomHudState`（700 ms 单次停留唤醒 + 90 ms 淡出后立即 `KillTimer` 归零 CPU）
- **平台图形与窗口层（`crates/ergonkit-platform/src/graphics/` & `win32/`）**：
  - `capture_dxgi.rs` / `capture_gdi.rs`：`capture_virtual_desktop`（HDR/scRGB 屏优先通过 `IDXGIOutput5::DuplicateOutput1` 声明 `R16G16B16A16_FLOAT` 浮点捕获，结合 `QueryDisplayConfig` / `DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL` 按每块显示器真实白电平执行 32 KB `ScRgbF16ToSrgbLut` 极速无过曝 sRGB 还原并容忍静止帧短暂超时；常规 SDR 走 `capture_monitors_gdi` 按在线显示器复用地块 `CreateDIBSection` + 单屏原子 `BitBlt` + 单趟融合 Alpha 写入，大幅削峰并跳过异形多屏死区）
  - `window_probe.rs`：`snapshot_visible_window_hierarchy`（沿 `EnumWindows` 严格从前到后 Z-Order 采集顶层窗口、`DWMWA_EXTENDED_FRAME_BOUNDS` + Win11 `DWMWA_VISIBLE_FRAME_BORDER_THICKNESS` 1px 轮廓剥离、最大化窗口工作区裁剪、`GetWindowRgnBox`、过滤幽灵/阴影辅助窗及 `EnumChildWindows` 子控件树）+ `AsyncUiaProber`（基于 `ElementFromHandle(target_hwnd)` + `ControlViewWalker` 逆序前景绘制序有界 DFS、过滤离屏元素与空透明浮层，输出由深到浅候选链交由冻结底图视觉边界校验）
  - `composer.rs`：`draw_annotation_item_on_rt`（复用 `TextFormatCache` 零每帧 COM/堆分配，文字标注采用纯净单趟默认「微软雅黑」绘制去除双次硬黑立体阴影）、`compose_annotated_image` 与 `compose_selection_image`（WIC + 软件 Direct2D 离屏 1:1 像素合成）
  - `clipboard_io.rs`：`write_region_to_clipboard` / `write_region_to_clipboard_returning_png` / `write_image_to_clipboard` / `write_image_to_clipboard_returning_png`（零 `crop_virtual` + 零中间 DIB `Vec` 直接在单一 `HGLOBAL` 构建 `CF_DIBV5`，并按选区行切片流式喂给 WIC 编码 `PNG` 且零拷贝返还字节流供分组异步持久化零重复编码复用）、`read_image_from_clipboard`、`read_png_file`、`clipboard_sequence_number` 与 `prompt_and_save_region_png` / `prompt_and_save_png`
  - `pin_store.rs`：`PinGroupStore`（管理 `data/pins/groups.json` 与 `<group_id>/index.json` + 标准 `.png`；启动仅加载轻量 JSON 元数据零像素读盘、按需懒启动低优先级后台线程原子落盘、连翻画册仅内存更新游标零写盘、退出前排空确保零丢失）
  - `dcomp_shared.rs`：`SharedDCompLease`（基于 `Rc<SharedDCompBackend>` 的 UI 线程懒加载共享 D3D11 / Direct2D 1.1 / DirectComposition GPU 后端，硬件优先自动降级 WARP；释放表面与归零设备时严格执行「解绑视觉树 → `dcomp.Commit()` → 释放子 COM → `d3d_ctx.ClearState()+Flush()` → `IDXGIDevice3::Trim()`」逆序冲洗，彻底消灭 3–5 秒驱动延迟内存滞留）
  - `overlay_host.rs`：`OverlayWindow`（优先使用共享 DirectComposition + `WS_EX_NOREDIRECTIONBITMAP` 硬件管线消除软件 D2D 三份全屏 CPU 冗余拷贝，超最大纹理尺寸自动降级软件 D2D；内置按 `mosaic_revision` 复用的马赛克 GPU 位图缓存、会话期缓存虚线 `ID2D1StrokeStyle`、`WM_KEYUP` 转发与 `Canvas2D` 偏移适配）
  - `pin_host.rs`：`PinWindowDelegate` 代理驱动的 DirectComposition 预乘 Alpha 贴图窗口宿主（纯净 `WS_POPUP | WS_EX_NOREDIRECTIONBITMAP` 零 `WS_THICKFRAME`/零毛玻璃、共享按需 D3D11/Direct2D 1.1/DirectComposition 后端、Plan B `replace_image_and_geometry_atomic` 原地复用 HWND/GPU 设备先冲旧纹理再传新底图实现严格 O(1) 显存画册轮播、全程 `LINEAR` 亚像素 UV 视口裁剪采样、预烘焙 `60×60` 9-Slice 纯外围人因柔光阴影消除 `12×` 中心 Overdraw、方案 A 固定画布 + 有序 `SetWindowRgn` 零闪动轮廓切换与关闭态外围 14px 跨进程点击穿透、方向键长按高刷自适应步进定时器 + `WM_KEYUP`/`WM_KILLFOCUS`/实时按键掩码自愈防卡键、拖拽期 `PeekMessageW` 队列合并 + 显示器刷新率奈奎斯特半帧节拍 + `DeferWindowPos` / `SWP_NOSENDCHANGING` 原子批位移 + 超屏平移 `WM_PAINT` 合并、GPU `IDCompositionEffectGroup::SetOpacity2` 无闪烁透明度、`Alt+滚轮` 画册翻页、标准箭头指针、防误触 `WM_MBUTTONUP` 重置 100% 缩放、可视区左上角防溢出省略号 HUD、设备丢失自动重建与四分区+画册/分组二级 `MF_POPUP` 右键菜单）
  - `toolbar_host.rs`：`FloatingToolbarWindow`（`WS_EX_LAYERED | WS_EX_NOACTIVATE` + 软件 WIC 32bppPBGRA + `UpdateLayeredWindow`，逐像素抗锯齿透明缝隙穿透且不抢贴图焦点）
- **共享 UI 与业务编排层（`crates/ergonkit-ui/src/widgets/toolbar.rs` & `crates/ergonkit-features/src/screenshot/`）**：
  - `ergonkit-ui::widgets::toolbar`：`paint_annotation_toolbar`（面向 `Canvas2D` 绘制 Snipaste 风格 14 类纯矢量图标与多语言悬浮说明气泡，零位图占用，截图遮罩与贴图悬浮工具栏 100% 共享复用）
  - `session.rs`：`ScreenshotCoordinator` & `ScreenshotOverlayView`（管理普通/快速截图会话生命周期、动态响应用户自定义贴图热键）
  - `pin_session.rs`：`PinSession` & `PinToolbarController`（编排贴图丝滑缩放动画、纯百分比 HUD、轮廓切换、非破坏性标注、关闭暂存/彻底销毁分流与浮动工具栏跟随）
  - `pin_manager.rs`：`PinWindowManager`（维护活跃贴图、`ClosedPinSnapshot` 已关闭暂存队列与一键恢复、剪贴板序列号原位快速贴图记忆及工作集修剪）

## 核心状态流转与跨组件链路

1. **普通截图 / 快速截图与原位快速贴图链路**：
   - 普通截图（默认 `F1`）：采用 Fluent 取景器美学（50% 聚焦暗罩、未锁定时 18% 全屏弱十字参考线、锁定后 L 型精密取景器角标 + 四边短胶囊与整边拖拽缩放、拖柄联动 `15×11` 严格 1:1 等比正方形像素放大镜且边缘零拉伸、全阶段支持方向键点按 1px / 长按平滑加速微调截屏点或选区、`Shift` 切换 `HEX/RGB`、`Space` 框选平移、自适应尺寸胶囊与初态底缘轻提示条），支持 7 类标注（含连续 20 档大小滑块与左右键微调）、复制、保存与自定义贴图热键原位贴图；
   - 快速截图（默认 `Shift+F1`）：统一普通截屏天蓝色系、去除闪电图标，通过「暗底衬 + 天蓝虚线剪影轮廓与虚线尺寸胶囊」清晰区分；选定区域松手或单击吸附窗口瞬间直接写入剪贴板（`CF_DIBV5` + `PNG`）并释放全屏内存，同时登记剪贴板序列号与原选区坐标供紧随其后的贴图热键原位贴图。
2. **视口裁剪 O(Screen) 恒定内存缩放与零离屏加载拖拽链路**：
   - 将「逻辑贴图范围（`logical_rect`，最高可达 500% 如 `9600×5400`）」与「实际 Win32 `HWND` / Direct2D 渲染视口（`viewport_rect = ⋃(logical_rect ∩ monitor.bounds)`）」彻底解耦：无论贴图放大至 500% 多大，实际渲染表面始终严格封顶在屏幕可见面积（如单屏 1080p ≤ `1920×1080` ≈ `8.3 MB`），彻底消除全屏 500% 缩放时 `ID2D1HwndRenderTarget::Resize(9600, 5400)` 产生的 `207 MB × 3~4 = 620~800 MB` WDDM/DWM 巨型后备缓冲与驱动池滞留；
   - 通过 Direct2D 亚像素浮点 `src_rect` UV 裁切与 `Matrix3x2` 视口平移矩阵实时从常驻底图（`8.3 MB`）硬件 `LINEAR` 采样渲染；全屏放大 100%→500% 与超屏拖入视野期间视口 `HWND` 尺寸零变化、零 `rt.Resize()` 分配、`< 0.5 ms` GPU 瞬时刷新，彻底消除“拖入屏幕边缘时逐块加载动画”现象；
   - 缩小时逐屏检测全部在线显示器交集：若贴图即将脱离所有屏幕安全可见区（露出 `< 32 px`，完整兼容负坐标副屏与异形多屏空洞），立即原子归位至缩小前所在显示器的工作区左上角（`set_geometry_atomic`），跨屏缩小时若仍在另一屏清晰可见则绝不误重置；
   - 可视区左上角绘制纯百分比胶囊（如 `500%`，放大超屏时依然可见），700 ms 停留期仅设 1 次单发定时唤醒，仅在最后 90 ms 淡出期 16 ms 刷新，结束即 `KillTimer` 回归 `0%` CPU。
3. **贴图分组持久化与 Plan B 单窗 $O(1)$ 画册轮播链路**：
   - 内置「默认分组」不持久化至磁盘，纯剪贴板 + 有界 QOI 内存暂存；预设「分组 1–5」及最多 20 个自定义分组将普通截图复制/贴图与快速截图自动持久化为 `data/pins/<group_id>/*.png`（复用写剪贴板 PNG 字节流零重复编码、后台低优先级线程异步落盘 0 ms 阻塞 UI），截图遮罩顶部防呆胶囊实时展示目标分组并支持 `Tab` 临场切组；
   - 非默认分组贴图采用 `PinImageBacking::DiskPng`（上传 GPU 后 CPU 像素 0 B 常驻）+ Plan B 单窗画册模型：刚截图按 `F3` 原位直显新图，切组未截图按 `F3` 唤出上次停留/最新图，继续按 `F3` / `PageUp` / `PageDown` / `[` `]` / `Alt+滚轮` 或右键翻页在唯一 `HWND` 内原地先释旧纹理再传新底图（严格 $O(1)$ 显存、0 写盘延迟），并支持右键「独立钉出此图」并排对比与「分组 ▶」跨组迁移（含默认组贴图转正持久化）；切离分组时自动关闭旧组画册触发 `trim_after_heavy_session` 释放显存。
4. **贴图四分区右键菜单与关闭/销毁分流链路**：
   - 区域 1（复制 / 另存为）→ 区域 2（工具栏 / 轮廓 / 缩放二级菜单 / 透明度二级菜单）→ 区域 3（关闭 / 销毁）→ 区域 4（原图像素 `W×H` 二级基本信息菜单）；
   - 「关闭」（及双击 / `Esc`）销毁 `HWND` 与渲染目标释放 GPU/USER 句柄，同时将轻量 `ClosedPinSnapshot` 暂存，可从托盘菜单「恢复已关闭的贴图」完整还原；「销毁」立即清空像素与标注永久释放。

## 已确认产品决策

1. **彻底移除贴图鼠标穿透**：不保留鼠标穿透交互及相关代码，保持贴图心智模型与右键菜单极简纯净。
2. **全程平滑缩放与纯百分比 HUD**：贴图放大统一采用 `LINEAR` 平滑滤波避免 ClearType 亚像素硬块高亮；左上角缩放角标仅显示纯百分比（如 `125%`）。
3. **贴图右键四分区结构**：严格按「(复制/另存为) | (工具栏/轮廓/缩放/透明度) | (关闭/销毁) | (像素 W×H 基本信息)」分组与二级子菜单排布。
