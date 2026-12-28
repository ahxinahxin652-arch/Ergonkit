# 极速截图、轻量标注与桌面贴图域（Screenshot & Pin）

## 业务职责与边界

- **负责**：全虚拟桌面极速抓屏（DXGI Desktop Duplication + HDR 色调映射 + GDI 自动降级）、全屏冻结遮罩选区、窗口与 UI 控件智能边界吸附、轻量矢量/马赛克标注与撤销重做、剪贴板双格式直发（`CF_DIBV5` + `PNG`）、本地快速存盘，以及无边框置顶桌面贴图（缩放、透明度、鼠标穿透、右键快捷菜单）的全生命周期管理。
- **不负责**：全局热键底层注册（`win32-hooks-system`）、鼠标手势轨迹识别（`mouse-gesture`）与全局设置窗宿主（`settings-ui-diagnostics`）。

## 关键入口与核心数据模型

- **纯逻辑层（`crates/ergonkit-core/src/screenshot/`）**：
  - `selection.rs`：`SelectionModel`（选区拖拽、8 方向句柄缩放、键盘微调 1px、窗口候选框吸附算法、多屏边界钳位）
  - `annotation.rs`：`AnnotationDocument`、`AnnotationItem`（`Rect` / `Ellipse` / `Arrow` / `Freehand` / `Mosaic` / `StepBadge` / `Text`）与 `UndoRedoStack`
  - `pin_state.rs`：`PinTransformState`（缩放比例 10%–500% 钳位、透明度 20%–100%、穿透态、边界约束）
- **平台图形层（`crates/ergonkit-platform/src/graphics/`）**：
  - `capture_dxgi.rs`：`DxgiScreenCapturer`（逐输出 `IDXGIOutputDuplication` 捕获至 D3D11 纹理 + HDR `R16G16B16A16_FLOAT` → SDR 8-bit 像素着色器色调映射）
  - `capture_gdi.rs`：`GdiFallbackCapturer`（`BitBlt` 兼容兜底，处理 RDP / DXGI 设备丢失 / 无效输出场景）
  - `window_probe.rs`：`WindowElementProbe`（先同步快扫 `EnumWindows` + `DWMWA_EXTENDED_FRAME_BOUNDS`，再由工作线程异步补充 UI Automation 控件树，绝不卡首帧）
  - `clipboard_io.rs`：`ClipboardImageIO`（WIC 编码 `PNG` + 生成 `CF_DIBV5` 同步写入剪贴板，兼顾微信/飞书/Photoshop/浏览器）
- **业务编排层（`crates/ergonkit-features/src/screenshot/`）**：
  - `session.rs`：`ScreenshotSession`（管理单次截图冻结态生命周期、拦截 ESC/双击/Enter、协调释放显存）
  - `toolbar.rs`：`AnnotationToolbar`（基于 `ergonkit-ui` Direct2D 渲染的紧凑浮动工具栏，自适应选区上下边缘避免出屏）
  - `pin_manager.rs`：`PinWindowManager`（维护所有活跃贴图窗口实例、滚轮缩放、透明度调节、鼠标穿透 `WS_EX_TRANSPARENT` 切换）

## 核心状态流转与跨组件链路

1. **极速冻结链路**：触发截图热键 → 若已有活跃截图会话则忽略重入 → `ScreenCapturer` 捕获全虚拟桌面帧（记录 QPC 耗时至 `[CAPTURE]`）→ 创建覆盖全虚拟桌面的 DirectComposition 无边框顶层窗并立即提交首帧（`< 50 ms`）→ 异步线程并行填充可见窗口矩形列表供鼠标悬停吸附。
2. **标注与导出链路**：
   - 框选确定后展示 `AnnotationToolbar` 与尺寸角标；用户每次绘制生成不可变 `AnnotationItem` 压入 `UndoRedoStack`；
   - 点击「复制/完成」、双击选区或按 `Enter`（固定行为，不提供改配为“直接贴图”或“自动保存本地副本”选项）：Direct2D 离屏目标将裁切底图 + 全部矢量/马赛克图元合成单张位图 → `ClipboardImageIO` 写入剪贴板 → 立即关闭遮罩并释放全部截图显存；需要贴图或存盘时显式通过工具栏按钮、`F3` 或 `Ctrl+S` 触发。
3. **贴图创建与显存回收链路**：
   - 点击「贴图」或按剪贴板贴图热键 → 仅将裁切后的单张轻量位图/纹理交给 `PinWindowManager` 生成无边框置顶窗；
   - 截图会话退出立即释放全屏冻结纹理、隐藏并销毁遮罩 `HWND`；当活跃贴图数降为 `0` 且空闲 5 秒后，调用 `IDXGIDevice3::Trim()` 归还 GPU 显存，日志 `[UI]` 核验工作集回落。

## 特殊约束、边界条件与耦合点

- **多屏混合 DPI 与负坐标**：跨多屏框选时，所有屏幕抓屏拼接到同一虚拟桌面物理坐标系（允许左上角为负值）；不同缩放比屏幕（如主屏 150%、副屏 100%）上的标注工具栏按所在屏 DPI 独立缩放，保证视觉物理尺寸一致且不模糊。
- **DXGI 异常无感降级**：遇到 `DXGI_ERROR_ACCESS_LOST`、远程桌面会话或全屏独占切换导致 DXGI 首帧失败时，单次会话自动无缝降级到 `GdiFallbackCapturer` 并写入 `[CAPTURE] fallback=gdi reason=...` 告警日志，用户无感知中断。
- **HDR 色彩防发灰**：通过 `DXGI_OUTPUT_DESC1::ColorSpace` 检测是否处于 HDR 广色域模式，启用轻量色调映射着色器，避免直接截取 16-bit 浮点缓冲导致微信发送后画面严重过曝发白。
- **鼠标穿透贴图恢复**：开启贴图鼠标穿透（`WS_EX_TRANSPARENT`）后，支持通过「全局贴图穿透切换热键」或托盘菜单一键解除穿透，防止贴图永远点不到关不掉。

## 已确认产品决策

1. **截图完成固定行为**：双击选区与按 `Enter` 均固定执行“复制到剪贴板并退出”，**不提供**改配为“直接贴图”或“自动保存一份副本到本地目录”的设置项（贴图与本地存盘分别通过显式操作触发）。
2. **贴图快捷交互**：贴图窗口右键点击弹出简洁操作菜单（复制 / 另存 / 透明度 / 鼠标穿透 / 关闭），双击贴图直接关闭（与 Snipaste 肌肉记忆一致）。
