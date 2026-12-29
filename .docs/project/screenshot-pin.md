# 极速截图、轻量标注与桌面贴图域（Screenshot & Pin）

## 业务职责与边界

- **负责**：全虚拟桌面极速抓屏（`< 1 ms` HDR 只读探测 + HDR 下 DXGI Desktop Duplication 色调映射 + SDR 下零黑屏极速 GDI `BitBlt`）、**普通截图 / 快速截图**双模式冻结遮罩、窗口与 UI 控件智能边界吸附、截图与贴图共享的 7 类轻量矢量/马赛克标注与撤销重做、剪贴板双格式直发（`CF_DIBV5` + `PNG`）、本地快速存盘，以及无边框置顶桌面贴图（缩放、透明度、鼠标穿透、右键「显示工具栏」悬浮标注编辑）的全生命周期管理。
- **不负责**：全局热键底层注册（`win32-hooks-system`）、鼠标手势轨迹识别（`mouse-gesture`）与全局设置窗宿主（`settings-ui-diagnostics`）。

## 关键入口与核心数据模型

- **纯逻辑层（`crates/ergonkit-core/src/screenshot/`）**：
  - `mod.rs`：`CaptureMode`（`Normal` 普通截图 / `Quick` 快速截图）
  - `selection.rs`：`SelectionModel`（选区拖拽、8 方向句柄缩放、键盘微调 1px、窗口候选框吸附算法、多屏边界钳位）
  - `annotation.rs`：`AnnotationTool`、`AnnotationItem`（`Rect` / `Ellipse` / `Arrow` / `Freehand` / `Mosaic` / `StepBadge` / `Text`）与 `UndoRedoStack`
  - `editor.rs`：`AnnotationEditor`（截图遮罩与桌面贴图共享的标注状态机、文字输入与单调递增 `mosaic_revision` 缓存版本号）
  - `toolbar_model.rs`：`ToolbarMode`（`Screenshot` / `PinEdit`）、`ToolbarAction` 与 `ToolbarLayout`（按所在屏 DPI 自适应缩放、防出屏自动翻转与命中测试）
  - `pin_state.rs`：`PinTransformState`（缩放比例 10%–500% 钳位、透明度 20%–100%、穿透态、边界约束）
- **平台图形与窗口层（`crates/ergonkit-platform/src/graphics/` & `win32/`）**：
  - `capture_dxgi.rs` / `capture_gdi.rs`：`capture_virtual_desktop`（HDR 走 DXGI + 色调映射并跳过 `LastPresentTime == 0` 空帧；常规 SDR 直接走 `CreateDIBSection + BitBlt` 零显卡驱动常驻）
  - `window_probe.rs`：`snapshot_visible_window_bounds` + `AsyncUiaProber`（同步快扫窗口 + 独立短生命周期线程异步补齐 UIA 控件树）
  - `composer.rs`：`draw_annotation_item_on_rt`、`compose_annotated_image` 与 `compose_selection_image`（WIC + 软件 Direct2D 离屏 1:1 像素合成）
  - `clipboard_io.rs`：`write_image_to_clipboard`（`CF_DIBV5` + `PNG`）、`read_image_from_clipboard`、`clipboard_sequence_number` 与 `prompt_and_save_png`
  - `overlay_host.rs`：`OverlayWindow`（全虚拟桌面 96 DPI 软件 Direct2D 遮罩，零克隆借用上传底图与 `Canvas2D` 偏移适配）
  - `pin_host.rs`：`PinWindowDelegate` 代理驱动的贴图窗口宿主（2D 缩放矩阵实时叠加标注渲染 + 右键「显示工具栏」菜单）
  - `toolbar_host.rs`：`FloatingToolbarWindow`（`WS_EX_LAYERED | WS_EX_NOACTIVATE` + 软件 WIC 32bppPBGRA + `UpdateLayeredWindow`，逐像素抗锯齿透明缝隙穿透且不抢贴图焦点）
- **共享 UI 与业务编排层（`crates/ergonkit-ui/src/widgets/toolbar.rs` & `crates/ergonkit-features/src/screenshot/`）**：
  - `ergonkit-ui::widgets::toolbar`：`paint_annotation_toolbar`（面向 `Canvas2D`，截图遮罩与贴图悬浮工具栏 100% 复用同一绘制代码）
  - `session.rs`：`ScreenshotCoordinator` & `ScreenshotOverlayView`（管理普通/快速截图会话生命周期、动态响应用户自定义贴图热键）
  - `pin_session.rs`：`PinSession` & `PinToolbarController`（编排贴图非破坏性标注、原图 1:1 坐标映射与独立浮动工具栏同步跟随）
  - `pin_manager.rs`：`PinWindowManager`（维护活跃贴图、穿透态、剪贴板序列号原位快速贴图记忆与全量回收）

## 核心状态流转与跨组件链路

1. **普通截图链路（默认 `F1`，可自定义）**：
   - 触发普通截图热键 → `capture_virtual_desktop` 零冗余拷贝拉起冻结遮罩 → 选定区域锁定后显示 8 控制柄与共享标注工具栏；
   - 支持 7 类标注、`Ctrl+Z`/`Ctrl+Y` 撤销重做、双击选区/`Enter`/「完成」复制剪贴板并退出、自定义贴图热键/「贴图」原位贴图、`Ctrl+S`/「保存」落盘 PNG。
2. **快速截图与原位快速贴图链路（默认 `Shift+F1` + `F3`，均可自定义）**：
   - 触发快速截图热键 → 绿色标识冻结遮罩（完整保留窗口/UIA 智能吸附与像素放大镜拾色）→ 框选松手或单击吸附窗口瞬间自动裁切并写入剪贴板（`CF_DIBV5` + `PNG`），立即关闭遮罩释放全屏内存；
   - 写入剪贴板同时在 `PinWindowManager` 登记系统剪贴板序列号与原选区坐标；用户紧接着按贴图热键且剪贴板未变时，优先在原选区位置原位贴图（重复触发按 `+24 px` 级联错开），外部复制图像则主屏居中。
3. **贴图右键「显示工具栏」与非破坏性标注链路**：
   - 右击贴图勾选「显示工具栏」→ 按需在贴图下方创建 `FloatingToolbarWindow`（底边空间不足自动翻转上方，绑定贴图 Owner Z-order，不抢贴图键盘焦点）；
   - 工具栏激活工具期间：左键在贴图内绘制标注（坐标映射回原图 1:1 像素空间，随贴图 10%–500% 缩放无损跟随），双击不误关贴图；未选工具时仍可自由拖动贴图与滚轮缩放（工具栏同步跟随）；
   - 点击工具栏「完成」或取消勾选右键「显示工具栏」→ 立即销毁浮窗释放资源，已绘标注非破坏性保留在贴图上（再次打开工具栏可继续撤销/追加，复制与另存自动按原图 1:1 高清合成）。

## 特殊约束、边界条件与耦合点

- **多屏混合 DPI 与负坐标**：跨多屏框选或拖动贴图跨屏时，所有坐标统一采用虚拟桌面有符号物理像素（`i32`），工具栏按目标所在显示器 DPI 独立重排缩放并防出屏钳位。
- **单线程 `RefCell` 非重入安全**：贴图 `PinSessionState` 与浮动工具栏回调通过 `ToolbarResponse` 解耦窗口尺寸变更与销毁，且调用模态另存对话框或跨窗 `set_bounds` 前均先释放借用。
- **鼠标穿透与资源归零回收**：贴图开启鼠标穿透时自动关闭其关联工具栏；截图遮罩关闭或全部贴图关闭后立刻释放全部位图与渲染目标并调用 `EmptyWorkingSet` 核验工作集回落。

## 已确认产品决策

1. **普通截图完成行为**：双击选区、`Enter` 与「完成」均固定执行“复制到剪贴板并退出”；需要快速无交互复制时使用「快速截图」模式。
2. **贴图工具栏交互与持久性**：贴图右键菜单顶部提供勾选式「显示工具栏」；工具栏右侧操作为「撤销 / 重做 / 复制 / 保存 / 完成」；收起工具栏仅销毁浮窗而保留标注，`Esc` 按「取消文字 → 取消工具 → 收起工具栏 → 关闭贴图」渐进回退。
