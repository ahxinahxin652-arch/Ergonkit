# 极速截图、轻量标注与桌面贴图域（Screenshot & Pin）

## 业务职责与边界

- **负责**：全虚拟桌面极速抓屏（`< 1 ms` HDR 只读探测 + HDR 下 DXGI Desktop Duplication 色调映射 + SDR 下零黑屏极速 GDI `BitBlt`）、**普通截图 / 快速截图**双模式冻结遮罩、窗口与 UI 控件智能边界吸附、截图与贴图共享的 7 类轻量矢量/马赛克标注与撤销重做、剪贴板双格式直发（`CF_DIBV5` + `PNG`）、本地快速存盘，以及无边框置顶桌面贴图（左上角锚点丝滑缩放、纯百分比缩放 HUD、硬件优先 `LINEAR` 平滑采样、动态透明度、轮廓边框开关、四分区二级右键菜单、关闭暂存恢复/彻底销毁与右键「工具栏」悬浮标注编辑）的全生命周期管理。
- **不负责**：全局热键底层注册（`win32-hooks-system`）、鼠标手势轨迹识别（`mouse-gesture`）与全局设置窗宿主（`settings-ui-diagnostics`）。

## 关键入口与核心数据模型

- **纯逻辑层（`crates/ergonkit-core/src/screenshot/`）**：
  - `mod.rs`：`CaptureMode`（`Normal` 普通截图 / `Quick` 快速截图）
  - `selection.rs`：`SelectionModel`（选区拖拽、8 方向句柄缩放、键盘微调 1px、窗口候选框吸附算法、多屏边界钳位）
  - `annotation.rs`：`AnnotationTool`、`AnnotationItem`（`Rect` / `Ellipse` / `Arrow` / `Freehand` / `Mosaic` / `StepBadge` / `Text`）与 `UndoRedoStack`
  - `editor.rs`：`AnnotationEditor`（截图遮罩与桌面贴图共享的标注状态机、文字输入与单调递增 `mosaic_revision` 缓存版本号）
  - `toolbar_model.rs`：`ToolbarMode`（`Screenshot` / `PinEdit`）、`ToolbarAction` 与 `ToolbarLayout`（按所在屏 DPI 自适应缩放、防出屏自动翻转与命中测试）
  - `pin_state.rs`：`PinTransformState`（左上角绝对锚点连续缩放、对数 `×1.12` 步进 + `100%` 磁吸、单边 `4096 px` / `16 MP` 渲染面积防爆天花板、`show_border` 轮廓开关、透明度 `20%–100%`）与 `ZoomAnimator`（基于 `MotionConfig` ~90 ms 缓出缩放插值及 700 ms 停留 + 90 ms 淡出 HUD 状态机）
- **平台图形与窗口层（`crates/ergonkit-platform/src/graphics/` & `win32/`）**：
  - `capture_dxgi.rs` / `capture_gdi.rs`：`capture_virtual_desktop`（HDR 走 DXGI + 色调映射并跳过 `LastPresentTime == 0` 空帧；常规 SDR 直接走 `CreateDIBSection + BitBlt`）
  - `window_probe.rs`：`snapshot_visible_window_bounds` + `AsyncUiaProber`（同步快扫窗口 + 独立短生命周期线程异步补齐 UIA 控件树）
  - `composer.rs`：`draw_annotation_item_on_rt`、`compose_annotated_image` 与 `compose_selection_image`（WIC + 软件 Direct2D 离屏 1:1 像素合成）
  - `clipboard_io.rs`：`write_image_to_clipboard`（`CF_DIBV5` + `PNG`）、`read_image_from_clipboard`、`clipboard_sequence_number` 与 `prompt_and_save_png`
  - `overlay_host.rs`：`OverlayWindow`（全虚拟桌面 96 DPI 软件 Direct2D 遮罩，零克隆借用上传底图与 `Canvas2D` 偏移适配）
  - `pin_host.rs`：`PinWindowDelegate` 代理驱动的贴图窗口宿主（硬件优先 `D2D1_RENDER_TARGET_TYPE_DEFAULT` + `IMMEDIATELY`、全程 `LINEAR` 平滑采样、动态按需 `WS_EX_LAYERED`、`SetWindowPos(SWP_NOMOVE | SWP_NOREDRAW)` + 同步 `RedrawWindow(RDW_UPDATENOW)` 同帧原子缩放、左上角纯百分比 HUD、按需 16ms 动画定时器、设备丢失自动重建与四分区二级 `MF_POPUP` 右键菜单）
  - `toolbar_host.rs`：`FloatingToolbarWindow`（`WS_EX_LAYERED | WS_EX_NOACTIVATE` + 软件 WIC 32bppPBGRA + `UpdateLayeredWindow`，逐像素抗锯齿透明缝隙穿透且不抢贴图焦点）
- **共享 UI 与业务编排层（`crates/ergonkit-ui/src/widgets/toolbar.rs` & `crates/ergonkit-features/src/screenshot/`）**：
  - `ergonkit-ui::widgets::toolbar`：`paint_annotation_toolbar`（面向 `Canvas2D`，截图遮罩与贴图悬浮工具栏 100% 复用同一绘制代码）
  - `session.rs`：`ScreenshotCoordinator` & `ScreenshotOverlayView`（管理普通/快速截图会话生命周期、动态响应用户自定义贴图热键）
  - `pin_session.rs`：`PinSession` & `PinToolbarController`（编排贴图丝滑缩放动画、纯百分比 HUD、轮廓切换、非破坏性标注、关闭暂存/彻底销毁分流与浮动工具栏跟随）
  - `pin_manager.rs`：`PinWindowManager`（维护活跃贴图、`ClosedPinSnapshot` 已关闭暂存队列与一键恢复、剪贴板序列号原位快速贴图记忆及工作集修剪）

## 核心状态流转与跨组件链路

1. **普通截图 / 快速截图与原位快速贴图链路**：
   - 普通截图（默认 `F1`）：锁定选区后显示 8 控制柄与共享标注工具栏，支持 7 类标注、复制、保存与自定义贴图热键原位贴图；
   - 快速截图（默认 `Shift+F1`）：选定区域松手或单击吸附窗口瞬间直接写入剪贴板（`CF_DIBV5` + `PNG`）并释放全屏内存，同时登记剪贴板序列号与原选区坐标供紧随其后的贴图热键原位贴图。
2. **贴图左上角锚点丝滑缩放与纯百分比 HUD 链路**：
   - 滚轮或右键「缩放」二级菜单更新对数目标倍率 → `ZoomAnimator` 唤醒 16ms 轻量定时器 → 每帧按 `SWP_NOMOVE | SWP_NOREDRAW` + `RedrawWindow(RDW_UPDATENOW)` 在同一帧内完成硬件 Direct2D 尺寸调整与 `LINEAR` 平滑绘制，同步更新关联浮动工具栏位置；
   - 左上角绘制纯百分比胶囊（如 `125%`），停止缩放后停留 `700 ms` + `90 ms` 淡出并立即 `KillTimer` 回归 `0%` CPU。
3. **贴图四分区右键菜单与关闭/销毁分流链路**：
   - 区域 1（复制 / 另存为）→ 区域 2（工具栏 / 轮廓 / 缩放二级菜单 / 透明度二级菜单）→ 区域 3（关闭 / 销毁）→ 区域 4（原图像素 `W×H` 二级基本信息菜单）；
   - 「关闭」（及双击 / `Esc`）销毁 `HWND` 与渲染目标释放 GPU/USER 句柄，同时将轻量 `ClosedPinSnapshot` 暂存，可从托盘菜单「恢复已关闭的贴图」完整还原；「销毁」立即清空像素与标注永久释放。

## 已确认产品决策

1. **彻底移除贴图鼠标穿透**：不保留鼠标穿透交互及相关代码，保持贴图心智模型与右键菜单极简纯净。
2. **全程平滑缩放与纯百分比 HUD**：贴图放大统一采用 `LINEAR` 平滑滤波避免 ClearType 亚像素硬块高亮；左上角缩放角标仅显示纯百分比（如 `125%`）。
3. **贴图右键四分区结构**：严格按「(复制/另存为) | (工具栏/轮廓/缩放/透明度) | (关闭/销毁) | (像素 W×H 基本信息)」分组与二级子菜单排布。
