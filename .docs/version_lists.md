# Ergonkit 版本发布历史（Version Lists）

> 按版本号从高到低倒序记录每次迭代的新增、优化与修复内容（严格遵循 `.docs/code_regular.md` 规范）。

---

## v1.3.0（2026-12-31）· 中迭代（贴图分组持久化、Plan B 单窗 O(1) 画册轮播与全界面零溢出防裁剪排版升级）
### 新增（Added）
- **贴图分组磁盘持久化引擎与零重复编码异步落盘管线（`ergonkit-core::screenshot::pin_group` / `ergonkit-platform::win32::pin_store` / `graphics::clipboard_io` / `ergonkit-features::screenshot::session`）**：
  - 新增纯安全逻辑注册表 `PinGroupRegistry`：内置「默认分组」（永不落盘、纯内存 QOI 暂存）、首次初始化预设「分组 1–5」及支持用户自定义增删改名（上限 20 个），配套持久化结构 `data/pins/groups.json` 与 `<group_id>/index.json` + 标准 `.png`（资源管理器可直接预览分享）；
  - 复用剪贴板导出阶段已算好的 PNG 字节流（`write_region_to_clipboard_returning_png` / `write_image_to_clipboard_returning_png`）零拷贝移交按需懒启动的低优先级后台写盘线程（`ergonkit-pin-io`，静默不启线程、空闲 0% CPU、退出优雅排空），普通截图复制/贴图与快速截图在非默认分组自动持久化且 **0 ms 额外编码、0 ms 阻塞 UI**；
  - 截图遮罩顶部新增极轻防呆分组胶囊（非默认分组提示目标组与数量，按 `Tab` 可临场切组或切回默认组不保存）。
- **Plan B 单窗 $O(1)$ 画册轮播、磁盘零常驻像素后端与跨组流转（`ergonkit-platform::win32::pin_host` / `ergonkit-features::screenshot::{pin_manager,pin_session}`）**：
  - 持久化贴图引入 `PinImageBacking::DiskPng`：上传 GPU 后立即释放原始位图且跳过 QOI 编码，CPU 像素常驻内存降至 **0 B**，仅导出/马赛克/设备重建时按需毫秒级读盘；
  - 非默认分组贴图采用 Plan B 单窗画册模型：刚截图按 `F3` 原位直显新图，切组未截图按 `F3` 唤出上次停留/最新图，继续按 `F3` / `PageUp` / `PageDown` / `[` `]` / `Alt+滚轮` 或右键菜单通过 `replace_image_and_geometry_atomic` 原地复用唯一 `HWND` 与 GPU 后端（先释旧纹理并 `Flush` 再传新底图，严格 $O(1)$ 显存封顶、翻页零磁盘写入）；
  - 贴图右键菜单新增画册翻页、「独立钉出此图」（共享磁盘路径零副本并排对比）、「分组 ▶」跨组迁移（支持默认组临时贴图转正持久化并释放内存 QOI）及「从分组删除」磁盘同步清理；切换激活分组自动关闭旧组画册并触发 `trim_after_heavy_session` 瞬时回收显存。
- **极简原生设置窗「贴图分组」管理卡片与托盘二级分组菜单（`ergonkit-ui::widgets` / `ergonkit-platform::win32::{tray,window_host}` / `ergonkit-features::settings::window` / `assets/locales/*.lang`）**：
  - 托盘右键菜单新增「分组 ▶」二级子菜单与悬停提示同步，一眼查看全部组及图片数量、快捷切换/打开目录/清空；
  - 设置窗「截图与贴图」页新增紧凑原生「贴图分组」卡片，采用单选圆点 + 省略号裁剪组名 + 数量胶囊 + 4 枚 `22×22 DIP` 纯矢量微图标（`MicroIcon`）及零子 `HWND` 纯 Direct2D 内联输入框（支持 `WM_CHAR` 中英文 IME 与超宽尾部跟随滚动），同步补齐 5 语种全部本地化文案与单测校验。

### 优化（Changed）
- **全局 DirectWrite 单行文本字符级省略号与硬件裁剪防溢出（`ergonkit-platform::graphics::d2d` / `win32::pin_host` / `ergonkit-core::screenshot::pin_group`）**：
  - 在 `TextFormatCache` 对所有不换行单行文本统一启用 `DWRITE_TRIMMING_GRANULARITY_CHARACTER` + 省略号标记，并在 `DrawText` 启用 `D2D1_DRAW_TEXT_OPTIONS_CLIP`，彻底根除设置窗超长组名/路径与画册窗窄图 HUD 超出组件宽度溢出的问题；
  - 画册左上角 HUD 复用既有 700 ms 自动淡出定时机制并按贴图视口宽度自适应收敛（宽图 `分组名 · 3/12` → 窄图 `3/12` → 极窄隐藏），零常驻视觉干扰与 0% 空载 CPU。

---

## v1.2.9（2026-12-31）· 小迭代（截屏与贴图方向键精细手感调优与公共驱动器去重、极简无数字滑块、马赛克 5–50 范围与统一白色确认图标）
### 优化（Changed）
- **调优截屏与贴图共享的方向键精细移动曲线并抽离统一驱动器（`ergonkit-core::screenshot::pin_state` / `ergonkit-features::screenshot::{mod,session,pin_session}`）**：
  - 将共享动力学参数调整为面向像素微调的克制手感：长按防误触死区由 `240 ms` 增大至 `360 ms`，加速坡道由 `700 ms` 拉长至 `1100 ms`，起步速度由 `140 px/s` 降至 `45 px/s`，临界极速由 `1600 px/s` 降至 `650 px/s`；
  - 将 `PinKeyMoveState` 亚像素累加器由 `f64` 精简为 `f32`（单实例缩减 8 字节），并在 `ergonkit-features::screenshot` 抽离单一共享的 `KeyMoveDriver`（`u8` 帧间隔）与 `vk_to_move_direction`，消除 `session.rs` 与 `pin_session.rs` 之间的重复按键常量、映射与定时编排代码。
- **精简工具栏大小滑块、调整马赛克半径范围为 `5–50 px` 并统一确认对勾为白色（`ergonkit-core::screenshot::{annotation,editor,toolbar_model}` / `ergonkit-ui::widgets::toolbar`）**：
  - 移除滑块右侧数字读数并收窄子栏宽度（`308 → 278 DIP`），减少工具栏分层位图内存占用与单次 `DrawText` 渲染开销；
  - 将 20 档马赛克半径精确映射为 `5..=50 px`，配套新增自适应 `mosaic_block_px`（`4..=16 px`）确保 `5 px` 最小半径点选涂抹绝不漏判网格块；
  - 将工具栏确认对勾（`✓`）由绿色调整为与其余图标一致的纯净白色及中性悬停态，视觉更加克制统一。

---

## v1.2.8（2026-12-31）· 小迭代（工具栏连续大小滑块与左右键微调、标注文字切换纯净微软雅黑缓存绘制、截屏全阶段方向键微调与 1:1 正方形像素放大镜）
### 新增（Added）
- **工具栏 3 档离散粗细重构为 20 档连续大小滑块，支持拖拽与左右方向键微调（`ergonkit-core::screenshot::{annotation,editor,toolbar_model}` / `ergonkit-ui::widgets::toolbar` / `ergonkit-features::screenshot::{toolbar,session,pin_session}`）**：
  - 将 `StrokeThickness` 重构为 `1..=20` 连续整数挡位（线条 `1–20 px` 步长 1px、文字 `14–52 px` 步长 2px、马赛克半径 `10–48 px` 步长 2px、序号半径 `10–29 px` 步长 1px，默认档位 `4`）；
  - 在截图与贴图共享子栏新增 `ToolbarSizeSliderSpec` 滑块组件（含实时配色比例预览点、天蓝进度轨、圆形滑柄与工具感知数值读数），支持鼠标点选/连续拖拽（含文字输入期间实时调节字号）以及标注工具激活态下 `← / →` 方向键逐级微调；补充连续档位与滑块归一化往返单测。
- **普通/快速截屏全阶段支持方向键 1px 点按与长按平滑加速微调（`ergonkit-platform::win32::overlay_host` / `ergonkit-features::screenshot::session`）**：
  - 复用 `PinKeyMoveState` 与 `clamp_pin_move_to_monitors`，在悬停取景、拖拽新建选区（普通/快速模式）、锁定后拉边缩放及锁定选区微调全阶段统一支持上下左右键点按 1px、240ms 死区后平滑加速至 1600 px/s，并同步调用 `SetCursorPos` 联动系统光标与放大镜，失焦/退场立即 `KillTimer` 归零 CPU。

### 优化与修复（Changed & Fixed）
- **标注文字切换为纯净默认「微软雅黑」并复用 `TextFormatCache` 缓存，消除立体黑影与每帧 COM/堆分配（`ergonkit-platform::graphics::{d2d,composer}` / `win32::{overlay_host,pin_host}`）**：
  - 移除原先双次绘制产生的 `+1.2px` 纯黑硬阴影（“立体字”观感），改为单趟默认 `Microsoft YaHei` 绘制；
  - 将 `TextFormatCache` 扩展 1 字节字体族缓存键并透传至 `draw_annotation_item_on_rt`，彻底消除标注渲染期间每帧重复调用 `CreateTextFormat` 与临时 `Vec<u16>` 分配，绘制调用与字形光栅开销直降 50%+。
- **修复截屏像素放大镜像素呈矩形拉伸（非 1:1）及靠屏幕边缘变形问题（`ergonkit-platform::win32::overlay_host` / `ergonkit-features::screenshot::session`）**：
  - 将放大镜采样重构为 `15×11` 奇数像素网格配合整数 `cell_px × cell_px` 严格 1:1 正方形像素映射，靠近屏幕边缘时按有效像素子区精准对应格位并填充深色越界衬底，彻底消除矩形拉伸与中心准星偏心。

---

## v1.2.7（2026-12-31）· 小迭代（新增贴图方向键精准微调/长按平滑加速与多屏边缘禁移，方案 A 彻底根治轮廓切换偶发闪动）
### 新增（Added）
- **贴图方向键精准移动与多显示屏边缘禁移（`ergonkit-core::screenshot::pin_state` / `ergonkit-platform::win32::pin_host` / `ergonkit-features::screenshot::pin_session`）**：
  - 在 `ergonkit-core` 新增纯逻辑状态机 `PinKeyMoveState`（点按即时移动 `1 px`，`Shift + 方向键` 即时步进 `10 px`；屏蔽操作系统 30 Hz 低刷按键重复，按住超过 `240 ms` 防误触死区后沿二次曲线平滑加速 `140 → 1600 px/s`，`700 ms` 达峰后恒速巡航；内置亚像素浮点累加器、8 方向标量归一化、反向急转重置加速与实时物理按键掩码自愈防卡键）；
  - 新增多屏几何钳位 `clamp_pin_move_to_monitors`：基于多显示器互不相交矩形并集面积充要条件，天然支持负坐标副屏与跨屏接缝无缝滑动，精准拦截异形 L 型多屏空洞，X/Y 分轴独立推进 + 整数二分实现高速撞边 `0 px` 严丝合缝贴边与斜向贴墙滑行，同时兼容鼠标预拖出屏外回拉与 500% 超屏贴图画幅平移；
  - `pin_host` 补齐 `WM_KEYUP`、`WM_KILLFOCUS` 与按屏幕刷新率自适应（60 Hz → `16 ms` / ≥120 Hz → `8 ms`）的短生命周期步进定时器（死区仅单次唤醒、松键/失焦/拖拽/弹菜单立即 `KillTimer` 归零 CPU），复用 `set_position_batched` / `DeferWindowPos` 零 GPU 重绘通道同步跟移浮动工具栏；补充动力学加速与多屏异形空洞/超屏钳位单测。

### 修复（Fixed）
- **采用方案 A（固定外围阴影画布 + 有序 `SetWindowRgn`）彻底根治关闭/开启贴图轮廓时的偶发 1 帧位移/拉伸闪动（`ergonkit-core::screenshot::pin_state` / `ergonkit-platform::win32::pin_host` / `ergonkit-features::screenshot::pin_session`）**：
  - 新增 `compute_pin_canvas_insets` 将窗口与 SwapChain 外围留白与「轮廓开关」解耦：切换轮廓时零 `SetWindowPos`、零 `IDXGISwapChain1::ResizeBuffers`、图片在窗口与屏幕坐标中 `0 px` 移动，彻底消除此前因 `WM_COMMAND` 持有 `RefCell` 导致同步渲染被跳过及 Win32 窗口管线与 DirectComposition 管线跨 VSync 异步竞争引发的 14×12 px 单帧跳动与拉伸闪烁；
  - 新增 `PinResponse::SyncBorder` 在释放代理借用后按严格相反顺序执行：关闭轮廓先单帧清空阴影并 `Commit` 再 `SetWindowRgn` 裁剪至精确图片区（外围 14px 透明边距 100% 跨进程点击穿透，并在缩放/恢复态自动同步裁剪区），开启轮廓先解除 `SetWindowRgn` 再单帧绘制柔光阴影并 `Commit`，全程零视觉跳变且严格守护 `HRGN` 防 GDI 句柄泄露。

---

## v1.2.6（2026-12-30）· 小迭代（消灭 GPU 销毁 3–5 秒阶梯回落与开 UI 稳态死冷页滞留：严格逆序 GPU 冲洗、堆压缩与热页保活回收）
### 修复（Fixed）
- **修复 `SharedDCompLease` Rust 字段 `Drop` 顺序陷阱与 D3D11/DComp 销毁未冲洗问题，消灭「45→20 MB / 22→15 MB」数秒延迟阶梯（`ergonkit-platform::graphics::dcomp_shared` / `win32::{overlay_host,pin_host}`）**：
  - 将 `SharedDCompLease` 由克隆持有 6 份 COM 句柄重构为 `Rc<SharedDCompBackend>` 零克隆借用，并在 `SharedDCompBackend` 持有 `ID3D11DeviceContext`；
  - 销毁截图遮罩与贴图表面时先显式 `SetTarget(None)` / `SetContent(None)` / `SetRoot(None)` 并清空全部表面对象，再触发 `flush_after_surface_release()`（`dcomp.Commit()` + `d3d_ctx.ClearState()` + `d3d_ctx.Flush()` + `IDXGIDevice3::Trim()`）；
  - 最后一个 GPU 租约释放时在 `SharedDCompBackend::drop` 中严格按「`dcomp.Commit()` → 释放 DComp/DWrite/D2D → `d3d_ctx.ClearState() + Flush()` → 释放 Context/Factory → 所有子对象归零后最终调用 `IDXGIDevice3::Trim()` → 释放设备」逆序同步回收，彻底消除驱动 3–5 秒异步延迟滞留。
- **优化 `AsyncUiaProber` 空闲态同步退出与重型会话后的精准冷页回收，解决打开设置 UI 时稳态卡在 15–20 MB 问题（`ergonkit-platform::diagnostics::mem_guard` / `graphics::window_probe` / `win32::window_host`）**：
  - `AsyncUiaProber` 新增 `in_probe` 标志：空闲等待态关闭时毫秒级同步 `join()` 确保 `IUIAutomation` 与 `CoUninitialize()` 在工作集修剪前释放（正处于慢跨进程探测时仍不阻塞 UI）；
  - 新增 `compact_process_heap()`（`HeapCompact`）与 `trim_after_heavy_session(gpu_backend_idle)`：当截屏遮罩或最后一张贴图销毁且 `shared_dcomp_active_refs() == 0` 时，执行堆压缩 + 冷页扫除将驱动/WIC/UIA/COM RPC/LFH 死冷页全部移出工作集，若轻量设置窗仍打开则自动投递 `WM_LIGHTWEIGHT_UI_WARM_REPAINT`（`< 1 ms` 从 Standby 仅拉回设置窗 ~10 MB 热页，彻底告别 +5–10 MB 死冷页永久滞留，同时关闭多张贴图中的一张时绝不干扰其余存活贴图）；补充 `trim_after_heavy_session` 门控单测。

---

## v1.2.5（2026-12-30）· 小迭代（削平截屏导出 77 MB 峰值：零中间拷贝直写剪贴板与先毁 GPU 遮罩再错峰导出/贴图）
### 优化（Changed）
- **剪贴板双格式导出升级为零中间裁剪、零中间 DIB `Vec` 直写架构（`ergonkit-platform::graphics::clipboard_io`）**：
  - 新增 `write_region_to_clipboard`、`encode_region_png_bytes` 与 `prompt_and_save_region_png`：直接在单一 `GMEM_MOVEABLE` `HGLOBAL` 中顺序写入 `BITMAPV5HEADER` 与自底向上选区行（消除原先 `build_bottom_up_dibv5_bytes` 的 `~8 MB` 中间 `Vec` 与二次全屏拷贝）；PNG 编码改为按选区行切片流式直喂 WIC `WritePixels`，彻底省去无标注场景的 `~8 MB` `crop_virtual` 克隆（单次导出削峰 `~16 MB`）；新增负坐标边界选区 PNG/DIBV5 逐像素精确往返单测。
- **截屏确认复制与转贴图改为「先毁全屏 GPU 遮罩 → 再错峰执行导出/建贴图」（`ergonkit-features::screenshot::session`）**：
  - 确认复制或转贴图时不再于全屏遮罩（双缓冲 `3840×1171` SwapChain + GPU 底图 `~51 MB`）仍存活时执行剪贴板编码与贴图创建：先通过 `CloseSession` 立刻隐藏并销毁全屏 GPU 遮罩表面与探测线程，再在 `on_closed` 错峰完成剪贴板直写（有标注时合成完立刻释放 `17 MB` `frozen` 再编码）或持轻量 `SharedDCompLease` 零重启交接至新贴图窗口（先释 `frozen` 再建贴图），显著削平截屏结束瞬时内存尖峰并实现松手 0 ms 瞬时收起遮罩。

---

## v1.2.4（2026-12-30）· 小迭代（彻底根治贴图拖动掉帧卡顿：常规/全屏零 ResizeBuffers 直通位移、9-Slice 零 Overdraw 外围阴影与高回报率鼠标节拍合并）
### 优化（Changed）
- **根除全屏/碰边贴图拖动时每像素 `IDXGISwapChain1::ResizeBuffers()` 与跨异形双屏视口抖动（`ergonkit-core::screenshot::pin_state`）**：
  - 升级 `compute_pin_viewport`：所有常规及任意单屏 `100%` 全屏贴图（逻辑宽高均 ≤ 系统最大单屏尺寸）保持恒定窗口尺寸直通交由 DWM 硬件裁切，拖出屏边或跨异形双屏接缝全程 **0 次 `ResizeBuffers`、0 次 GPU 重绘**；仅在放大超单屏尺寸（如 `200%–500%`）时启用视口裁剪封顶显存；补充 `100%` 全屏拖边与跨双屏恒定尺寸单测。
- **将贴图外围柔光阴影升级为预烘焙 `60×60` 9-Slice 纹理，GPU 像素填充开销直降 99.6%+（`ergonkit-platform::win32::pin_host`）**：
  - 使用解析圆角矩形 SDF 在初始化时一次性烘焙 `60×60`（14.4 KB）预乘 Alpha 人因双层柔光阴影贴图（中心 `32×32` 严格全透明零侵入），单帧仅绘制 4 条纯外围窄边 + 最多 4 个外角，彻底消除原 `12×` 全屏实心圆角 Overdraw（1080p 单帧阴影填充面积从 ~2,590 万像素降至 ~8.8 万像素）；补充 9-Slice 中心零侵入与平滑衰减单测。
- **拖拽消息管线丝滑化，彻底消除 1000Hz+ 高回报率鼠标轰炸 DWM 掉帧（`ergonkit-platform::win32::{pin_host,toolbar_host}` / `ergonkit-features::screenshot::pin_session`）**：
  - 拖拽模式启用 `PeekMessageW(WM_MOUSEMOVE, PM_REMOVE)` 队列合并 + 按当前显示器刷新率自适应计算的奈奎斯特半帧节拍（60Hz→8ms / 144Hz→3.5ms / 240Hz→2.1ms）与停手 8ms/松手末像素补齐；
  - 统一附加 `SWP_NOSENDCHANGING` 跳过冗余同步消息往返，带工具栏拖拽改走 `BeginDeferWindowPos/DeferWindowPos/EndDeferWindowPos` 单帧原子批移；超屏放大图平移/拖边重绘交由 `WM_PAINT` 合并提交，避免高频 `Present(0)` 塞爆双缓冲交换链。

---

## v1.2.3（2026-12-30）· 小迭代（内存优化阶段 4：活跃可见窗原子计数与静默态单次工作集修剪，消除开窗软缺页抖动）
### 优化（Changed）
- **统一进程工作集修剪策略并消除重复 `EmptyWorkingSet` 与开窗态热页误逐出（`ergonkit-platform::diagnostics::mem_guard` / `win32::{window_host,overlay_host,pin_host,toolbar_host}` / `ergonkit-features::screenshot::pin_manager` / `ergonkit-app`）**：
  - 在 `mem_guard` 新增原子 RAII 租约 `VisibleWindowLease`（覆盖设置窗、截图遮罩、桌面贴图及贴图悬浮工具栏 4 类可见窗口）与 `trim_working_set_if_idle()`；
  - 移除原先关闭最后一张贴图时 `pin_host` 与 `pin_manager` 连续两次重复调用 `EmptyWorkingSet` 的冗余路径；当设置窗或其它贴图仍在打开态时，仅通过 `IDXGIDevice3::Trim()` 与 `Vec::shrink_to_fit()` 真实释放显存与提交内存，不再暴力逐出在用 UI 的热页（消除动鼠标即触发数千次软缺页回升的卡顿），仅当全部可见窗口彻底归零回归托盘静默态时执行单次 `EmptyWorkingSet` 压低常驻工作集至 `~1–1.5 MB`；补充 `VisibleWindowLease` 计数与静默修剪门控单测。

---

## v1.2.2（2026-12-30）· 小迭代（内存优化阶段 3：多屏分块复用地块 GDI 抓屏与单趟融合 Alpha 写入）
### 优化（Changed）
- **升级 GDI 抓屏为按在线显示器分块复用地块模式并融合单趟 Alpha 写入（`ergonkit-platform::graphics::capture_gdi` / `capture_dxgi` / `ergonkit-core::screenshot::image_buffer`）**：
  - 新增 `capture_monitors_gdi`：多屏环境下仅按最大单屏分辨率创建 1 枚可复用 `CreateDIBSection`（双/三屏瞬时临时 DIB 峰值直降 `50%–67%`），逐屏执行单屏内零撕裂的原子 `BitBlt`，彻底跳过异形多屏虚拟桌面空洞像素；
  - 将 `BgraImage::blit_sub_image` 与 `capture_virtual_desktop_gdi` 原先「整行拷贝 + 独立二次循环刷 `alpha = 255`」重构为基于 `as_chunks::<4>` 的单趟融合写入，减少一次全屏内存带宽遍历；新增 `tiled_monitor_gdi_capture_produces_opaque_full_virtual_bounds` 实机单测。

---

## v1.2.1（2026-12-30）· 小迭代（内存优化阶段 2：纯 Rust QOI 无损压缩活跃贴图底图与有界暂存队列）
### 优化（Changed）
- **新增零依赖纯 Rust QOI 无损极速图像压缩（`ergonkit-core::screenshot::compact_image` / `ergonkit-features::screenshot::pin_session` / `pin_manager`）**：
  - 在 `#![forbid(unsafe_code)]` 纯领域层实现完整无损 QOI 编解码 `CompactBgraImage`（支持 `RUN` / `INDEX` / `DIFF` / `LUMA` / `RGB` / `RGBA` 全操作码，桌面 UI 截图可达 `8×–25×` 压缩比，1080p 单帧编解码仅 `~5–10 ms`）；
  - 活跃桌面贴图在首次将原始 `BgraImage` 上传至 GPU `ID2D1Bitmap` 后，立即于 `on_attached` 释放 `8–15 MB` CPU 原始像素缓冲，浏览/拖拽/10%–500% 缩放期间仅在 CPU 保留 `~0.4–1.2 MB` QOI 压缩流（仅在导出复制/保存、马赛克编辑或设备丢失重建时毫秒级按需解码，退出工具栏即刻释放），单张与多张全屏贴图专用内存均显著降低；
  - `ClosedPinSnapshot` 直接零重编码复用 `CompactBgraImage`，并引入 **最多 12 条 / 16 MB 压缩预算**的 FIFO 淘汰保护，彻底消除长期开关贴图导致的提交内存无界堆积；补充 QOI 1080p 压缩比与逐像素无损往返、噪点 RGBA 边界及暂存队列 FIFO 淘汰 3 项单测。

---

## v1.2.0（2026-12-30）· 中迭代（内存优化阶段 1：共享 DirectComposition 硬件截图遮罩与马赛克位图 GPU 缓存，截图峰值内存直降 ~50%）
### 优化（Changed）
- **抽离共享 GPU 后端并将全虚拟桌面截图遮罩升级为 DirectComposition 硬件管线（`ergonkit-platform::graphics::dcomp_shared` / `win32::overlay_host` / `win32::pin_host` / `ergonkit-features::screenshot::session`）**：
  - 将原先仅服务于贴图的 D3D11 / Direct2D 1.1 / DirectComposition 懒加载设备抽离为 RAII 引用计数租约 `SharedDCompLease`，由截图遮罩与所有桌面贴图统一共享；从截图直接点击「贴图」零驱动重初始化、零驱动内存叠加，最后一个窗口关闭即自动 `IDXGIDevice3::Trim()` 并彻底销毁设备；
  - `OverlayWindow` 优先启用 `WS_EX_NOREDIRECTIONBITMAP` + `IDXGISwapChain1(DXGI_ALPHA_MODE_IGNORE)` + `ID2D1DeviceContext` 硬件渲染（超单张最大纹理尺寸或受限环境无缝回退软件 Direct2D），彻底消灭原先软件 Direct2D 产生的 3 份 CPU 全虚拟桌面冗余位图（`desktop_bmp` + 软件后备缓冲 + DWM 重定向缓冲），大幅压低双屏截图专用内存并将拖动/缩放帧率提升至全 GPU 合成；
  - 在 `OverlayCanvas` 新增按 `mosaic_revision` 复用的 `draw_cached_bgra_patch` GPU 位图缓存（消除马赛克标注每帧重复上传整块选区位图的内存抖动），并修正 `overlay_host` 销毁顺序为「先释放 GPU 后端 → 回调 `on_closed` 清空 `frozen` / `window_nodes` → 再修剪进程工作集」；补充 `SharedDCompLease` 引用计数复用与自动回收实机单测。

---

## v1.1.9（2026-12-30）· 小迭代（彻底消除截屏自动选区 1px 外沿两段跳变与网页隐形/被遮挡 DOM 乱框）
### 修复（Fixed）
- **根治截屏自动选区「先选含 1px 轮廓外沿（如 `182×462`）再跳回实体（`180×460`）」与单像素外沿残留（`ergonkit-platform::graphics::window_probe` / `ergonkit-core::screenshot::selection` / `ergonkit-features::screenshot::session`）**：
  - 在首帧同步窗口快扫阶段直接查询 Win11 `DWMWA_VISIBLE_FRAME_BORDER_THICKNESS`（Win10 回退客户区 1–2px 对照），于遮罩显示前即精确剥离 DWM 1px 可见外框，并在 `refine_window_frame_bounds` 中放宽支持 `d = 1` 单像素阶跃收紧（普通 DWM 窗扫 `3px`、自绘阴影分层窗扫 `16px`，同时保护贴桌面边缘的最大化窗口零误裁）；
  - 统一过滤占父窗面积 `≥ 94%` 的近等大根内容包装框，并按系统实时鼠标位置（`current_cursor_position`）于首帧即刻完成初始吸附，彻底消除先外扩后收缩的两阶段跳变。
- **彻底解决浏览器/现代应用自动选区莫名选中穿切弹窗与表格的不规整矩形问题（`ergonkit-platform::graphics::window_probe` / `ergonkit-core::screenshot::selection`）**：
  - 将后台 `AsyncUiaProber` 遍历顺序由先到后改为与浏览器/WPF/WinUI 视觉绘制 Z-Order 一致的 **从后往前（`GetLastChildElement` → `GetPreviousSiblingElement`）有界 DFS**，过滤 `CurrentIsOffscreen == true` 的离屏元素，穿透空全屏透明遮罩并优先截断命中前景 Modal 弹窗（如 Element-UI `el-dialog`），不再被底层被遮挡的 `<div>` 抢占；
  - 在 `ergonkit-core` 新增零 `unsafe` 的图像空间视觉边界一致性校验器 `is_visually_coherent_subrect`：对 UIA 由深到浅候选链与子窗口逐一采样冻结 1:1 底图四边法向梯度（允许 ±1px 缩放抗锯齿容差），要求四边均不得穿切空白且至少 3 边具备强像素边界支持，自动丢弃无视觉边界的隐形 DOM 布局盒子并回退至最深真实可见控件/弹窗或精准窗体；新增 1px 外沿收紧与穿切假框拒绝单测。

---

## v1.1.8（2026-12-30）· 小迭代（贴图重构为 DirectComposition 零毛玻璃纯外围柔光阴影、截图自动选区 Z-Order 贴边精准升级）
### 优化（Changed）
- **贴图视觉与底层合成管线重构：移除内边框与毛玻璃激活边，改用人因视觉科学纯外围柔光阴影（`ergonkit-core::screenshot::pin_state` / `ergonkit-platform::win32::pin_host` / `ergonkit-features::screenshot::pin_session`）**：
  - 回退 `v1.1.7` 贴图引入的 `WS_THICKFRAME` + `DwmExtendFrameIntoClientArea` 非客户区玻璃扩展与 2px 逆光内边，彻底消除点击贴图出现毛玻璃边缘、以及小贴图/缩小态触发系统 `SM_CXMINTRACK` 拉伸畸变的问题；
  - 升级为纯净 `WS_POPUP | WS_EX_NOREDIRECTIONBITMAP` + UI 线程懒加载共享的 D3D11 / Direct2D 1.1 / DirectComposition 预乘 Alpha 单窗管线（最后一张贴图关闭即刻 `IDXGIDevice3::Trim()` 并彻底释放，完整保留视口裁剪 `O(screen)` 恒定内存架构）；
  - 在图片真实像素严格外围（`0px` 侵入画面、无任何蓝色或白色内边框，离屏裁切边自动归零 `compute_pin_shadow_insets`）绘制 3 层紧贴接触影 + 9 层立方衰减环境柔光影（冷墨色 `rgb(8,12,20)`、总峰值 α ≈ 0.31、顶光微下偏，兼顾图底分离抓取注意力与克制自然感），右键菜单「轮廓」直接控制该外围阴影显隐；
  - 透明度（`Ctrl+滚轮`）改为 `IDCompositionEffectGroup::SetOpacity2` 全 GPU 无闪烁同步淡化图片与阴影；保留标准箭头指针 `IDC_ARROW` 与鼠标中键一键复位 100% 缩放，并将中键重置升级为 `WM_MBUTTONUP` 且在拖拽/标注/文字输入期间防误触；补充 `compute_pin_shadow_insets` 单测。

### 修复（Fixed）
- **彻底修复截图自动选区落在窗口外 3–10px 与穿透误选底层窗口的问题（`ergonkit-core::screenshot::selection` / `ergonkit-platform::graphics::window_probe` / `ergonkit-features::screenshot::session`）**：
  - 重构 `window_probe` 同步快扫为严格按 `EnumWindows` 从前到后 Z-Order 排列的 `WindowSnapNode` 窗口树：过滤零透明分层窗、壁纸窗与纯阴影辅助类；读取 `DWMWA_EXTENDED_FRAME_BOUNDS` 与 `GetWindowRgnBox` 收紧边界，对最大化窗口（`IsZoomed`）自动裁剪至所在显示器工作区消除 7–8px 溢出，并同步收集严格裁剪于父窗内的 `EnumChildWindows` 子控件；
  - 针对微信、QQ、钉钉、Electron / Qt 等自带 4–16px 外围透明阴影的 `WS_EX_LAYERED` 无边框窗口，在 `ergonkit-core` 新增零 `unsafe` 的 `refine_layered_window_bounds` 冻结底图四边梯度阶跃收紧算法（含 `d = 0` 贴合零误裁保护），精准剥离外围阴影留白；
  - 修复后台 `AsyncUiaProber` 原先调用 `ElementFromPoint` 被全屏置顶截图遮罩阻挡及返回未裁剪 `GetWindowRect` 的缺陷，改为根据 Z-Order 命中的最顶层 `target_hwnd` 执行 `ElementFromHandle` + `ControlViewWalker` 有界下探，并与父窗精修边框求交确保永不外扩；补充 Z-Order 遮挡优先与分层窗阴影收紧 2 项核心单测。

---

## v1.1.7（2026-12-29）· 小迭代（快速截屏虚线剪影重设计、贴图 Snipaste 逆光边缘与零内存 DWM 阴影、Fluent 取景器截屏交互全面升级）
### 新增（Added）
- **截屏界面升级「Fluent 取景器美学流（方案 B）」与多项高阶效率交互（`ergonkit-core::screenshot::selection` / `ergonkit-platform::win32::overlay_host` / `ergonkit-ui::widgets::toolbar` / `ergonkit-features::screenshot::session`）**：
  - 选区锁定态采用 **L 型精密取景器角标 + 四边精致短胶囊** 与双层外暗内亮高对比边框，未锁定态叠加当前屏内 18% 透明度全屏十字对齐参考线，并升级工具栏与放大镜为双层外暗内亮立体浮层描边；
  - 新增**四边整边拖拽缩放**（无需瞄准边中点，四角优先命中）、**拖柄/拖边联动 11×11 精修放大镜**（新增中心十字轴线与 `X, Y` + `W × H` 双行清晰排版）、按 **`Shift` 一键切换 `HEX / RGB`**（防按键连发抖动，按 `C` 同步按当前格式复制）、**框选拖拽期间按住 `Space` 平移选区**（Photoshop/Figma 同款体验，多屏负坐标边界安全钳位）、自适应宽度尺寸胶囊、工具栏贴图按钮动态附加用户自定义热键提示与选区锁定初态底缘 5 语种轻提示条（动笔或微调自动隐藏）；全部视觉与交互均基于现有 Direct2D 画布，严格 `+0 KB` 额外内存。
- **贴图交互新增鼠标中键一键重置 100% 缩放（`ergonkit-platform::win32::pin_host` / `ergonkit-features::screenshot::pin_session`）**：
  - 捕获 `WM_MBUTTONDOWN` 直连 `zoom_to_percent(100)`，单击鼠标中键即刻复位 100% 并弹出左上角百分比 HUD 与多屏防出屏保护；同时将贴图默认与拖拽态鼠标指针由四向十字改为标准箭头 `IDC_ARROW`（仅编辑态标注工具按需切为 `Cross` / `IBeam`）。

### 优化（Changed）
- **快速截屏模式视觉重设计（`ergonkit-platform::win32::overlay_host` / `ergonkit-features::screenshot::session`）**：
  - 移除快速截屏的 `⚡` 闪电图标与绿色系，全面统一为与普通截屏一致的天蓝主题色 `#4CC2FF`；在遮罩宿主中缓存复用单枚 `ID2D1StrokeStyle` 虚线画笔，以「暗底对比衬线 + 天蓝虚线剪影轮廓」及虚线微边自适应尺寸胶囊优雅区分快速截屏态，零每帧堆分配。
- **贴图边缘升级 Snipaste 风格逆光玻璃边缘 + Win10/11 原生 DWM 四周柔和阴影（`ergonkit-platform::win32::pin_host`）**：
  - 替换原先生硬的实心青蓝双框，改用外 `1px` 低透明暗底（白底防融边）+ 内 `1px` 顶/左微亮底/右柔和的双阶玻璃逆光边缘（开启标注工具栏编辑态自动切为天蓝提示），完全复用单画刷零内存增量；
  - 采用 `WS_THICKFRAME` + `WM_NCCALCSIZE(0)` + `WM_NCHITTEST(HTCLIENT)` + `DwmExtendFrameIntoClientArea` 激活系统原生 DWM 四周柔和阴影，并在 Win11 上附加 `DWMWCP_DONOTROUND`（防裁切贴图四角像素）与 `DWMWA_BORDER_COLOR = DWMWA_COLOR_NONE`（屏蔽系统默认彩边），由 `dwm.exe` 统一 GPU 合成，严格不启用冗余 `WS_EX_LAYERED` 外扩表面，保持进程工作集零增量。

---

## v1.1.6（2026-12-29）· 小迭代（彻底修复 Windows HDR 显示器截屏过曝发白问题）
### 修复（Fixed）
- **升级 `IDXGIOutput5::DuplicateOutput1` 捕获原生 16-bit 浮点 HDR 桌面并按每屏真实 `SDRWhiteLevel` 归一化（`ergonkit-platform::graphics::capture_dxgi` / `ergonkit-core::screenshot::image_buffer`）**：
  - 修复原代码调用旧接口 `IDXGIOutput1::DuplicateOutput` 导致 DWM 在 HDR 模式下强制把 16-bit 线性 scRGB 桌面硬裁切降格为 8-bit `B8G8R8A8_UNORM`（所有 `> 80 nits` 的中浅灰、背景与文字全部炸白过曝，且浮点色调映射成为死代码）的问题；现优先调用 `IDXGIOutput5::DuplicateOutput1` 显式声明支持 `DXGI_FORMAT_R16G16B16A16_FLOAT`，并在 `detect_any_hdr_output` 中同步覆盖 `DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709`（scRGB / ACM）；
  - 通过 Win32 `QueryDisplayConfig` + `DisplayConfigGetDeviceInfo(DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL)` 按每块活跃显示器设备名精确查询真实白电平倍率（`SDRWhiteLevel / 1000.0`，例如 440 nits 对应 `5.5x`），取代原先硬编码 `1.0`；重构 `tonemap_scrgb_to_srgb8` 在归一化后的 `[0.0, 1.0]` 区间严格 1:1 还原 sRGB（保证 `#FFFFFF` 与浅灰层次既不过曝也不被压灰），并新增 32 KB `ScRgbF16ToSrgbLut` 查表器消除逐像素 `powf` 性能瓶颈；
  - 放宽 HDR 场景下 `AcquireNextFrame` 对短暂 `DXGI_ERROR_WAIT_TIMEOUT` 与首帧光标元数据空帧的等待窗口（8 次 × 25 ms，支持 `AccumulatedFrames > 0`），避免静止 HDR 桌面误回退至不感知 HDR 的 GDI `BitBlt`；新增高白电平 5.5x 还原、全量 65536 位模式 LUT 一致性与 `DisplayConfig` 白电平实机单测。

---

## v1.1.5（2026-12-29）· 小迭代（视口裁剪恒定内存贴图架构根治 500% 放大 800MB 飙升与离屏拖入加载动画、精简放大镜文案防越界）
### 优化（Changed）
- **贴图渲染升级「视口裁剪（Viewport-Clipped）」O(Screen) 恒定内存架构（`ergonkit-core::screenshot::pin_state` / `ergonkit-platform::win32::pin_host` / `ergonkit-features::screenshot::pin_session`）**：
  - 将逻辑贴图包围盒（`PinTransformState::bounds()`）与实际 Win32 `HWND` / Direct2D 渲染表面（`compute_pin_viewport`）彻底解耦，仅按在线多屏可见交集创建与维护渲染目标（1080p 单屏全屏放大至 500% 时表面恒定封顶 `1920×1080` ≈ `8.3 MB`，不再分配 `9600×5400` ≈ `207 MB × 3~4` 的巨型 SwapChain / DWM 重定向缓冲与 WDDM 驱动滞留池），将 500% 缩放峰值内存从 `620–800 MB` 骤降至约 `40–55 MB` 恒定水平（缩回 10% 或反复 10%↔500% 缩放亦零波动、零 220 MB 滞留）；
  - 通过 Direct2D 亚像素 `D2D_RECT_F` UV 裁切采样与 `Matrix3x2` 视口平移矩阵渲染底图、无损矢量标注与真实逻辑轮廓线（离屏边自动硬件裁切不画伪边框），放大超屏拖动离屏区域进入视野时直接 `< 0.5 ms` GPU 瞬时更新 UV 偏移（`repaint_now`），彻底消除 DWM/WDDM 巨型表面惰性换页引起的「边缘逐块加载动画」；
  - 贴图 `WM_DESTROY` 释放 Direct2D 资源后立即执行 `trim_process_working_set()`，同时缩放 HUD 文本切换为 `TextFormatCache::encode_utf16` 零分配复用缓冲，且逻辑上限放宽至 `32768 px` 使 4K 截图亦可顺畅直达 `500%`；新增多屏/500%/离屏回退视口裁剪单测。

### 修复（Fixed）
- **修复截屏放大镜底部退出说明文字超宽溢出组件边界（`ergonkit-core::common::i18n` / `assets/locales/*.lang`）**：
  - 同步精简 5 套语言包中 `overlay.tip_normal` 与 `overlay.tip_quick` 文案，移除「右键/Esc 退出」等冗长尾部提示，保证 `156 DIP` 放大镜在全部 5 种语言下均完整居中不越界。

---

## v1.1.4（2026-12-29）· 小迭代（#ECF4FD 轻盈淡蓝色阶重构、Snipaste 风格纯图标工具栏与 5 语种悬浮说明、关闭按钮手型指针）
### 新增（Added）
- **Snipaste 风格纯矢量图标工具栏与 5 语种悬浮说明气泡（`ergonkit-core::screenshot::toolbar_model` / `ergonkit-ui::widgets::toolbar` / `assets/locales/*.lang` / `ergonkit-features::screenshot`）**：
  - 截图遮罩与贴图浮动工具栏全面告别文字按钮，重构为 `30×28 DIP` 紧凑三段式纯矢量图标栏（标注工具 7 项 | 撤销/重做 | 取消/贴图/保存/完成 或 复制/保存/完成），涵盖矩形、椭圆、对角箭头、铅笔、3×3 棋盘格马赛克、圆环序号、衬线 T、回退/重做弧箭、取消 ×、斜向图钉、软盘保存、双页复制与完成 ✓ 共 14 枚零位图纯 Direct2D 矢量图标，整栏宽度精简约 35%；
  - 在 `ToolbarLayout` 内置透明穿透悬浮提示带（`tooltip_band_local`，自动避让调色子栏与屏幕上下边界），鼠标悬停任意图标即时浮现当前激活语言的精准说明气泡（如「箭头」「马赛克」「Arrow」「モザイク」「화살표」），零额外 HWND、零悬停重建闪烁，并同步将截图放大镜提示纳入全部 5 套按需语言包（`en` / `zh-CN` / `zh-TW` / `ja` / `ko`）。

### 优化（Changed）
- **浅色模式以 `#ECF4FD` 为基准建立柔和清透蓝色阶（`ergonkit-ui::theme`）**：
  - 以 `#ECF4FD` 为内容画布基准色，向上调整侧边栏（`#F3F8FE`）、按钮与控件底面（`#F5FAFF`）、卡片底面（`#F8FBFF`）为更轻盈的浅蓝，向下调整分段底槽（`#E7F1FC`）、悬停态（`#E2EEFC` / `#E4EFFC`）、选中态（`#D8E9FC`）与强调蓝（`#227CE0`），解决原先侧边栏与按钮偏蓝偏重的问题。
- **窗口关闭按钮悬停切换 pointer 手型指针（`ergonkit-platform::win32::window_host`）**：
  - 在 `WM_SETCURSOR` 拦截非客户区 `HTCLOSE` 命中码并设为 `IDC_HAND`，悬停设置窗口右上角原生关闭按钮 `×` 与截图工具栏 `×` 按钮均统一呈现 pointer 手型光标。

---

## v1.1.3（2026-12-29）· 小迭代（全局暂停全链路生效修复、淡蓝浅色美学升级与单语言按需加载多语言引擎）
### 新增（Added）
- **常规设置多语言切换与单语言按需内存加载架构（`assets/locales/*.lang` / `ergonkit-core::common::i18n` / `ergonkit-platform::win32::locale` / `ergonkit-app/build.rs`）**：
  - 在「常规」页「全局暂停」正下方新增「语言」下拉选择框，支持 `English`、`简体中文`、`繁體中文`、`日本語`、`한국어` 5 种语言；首次启动通过 `GetUserDefaultLocaleName` 自动匹配操作系统语言，无法获取或不在支持列表内自动回退 `English`；
  - 5 份语言资源分别以独立 `RT_RCDATA` 资源 ID（`201..=205`）嵌入 PE `.rsrc` 节（同时支持外部 `locales/<code>.lang` 覆盖），结合单一连续平铺内存池 `LocaleCatalog`（单次堆分配 ~3 KB、零 `HashMap`），运行时严格仅加载当前选中的 1 种语言，未选语言依赖 OS 惰性分页不进入工作集；切语言即刻 Drop 释放旧 Arena 并热刷新设置窗标题、DirectWrite 区域字形、系统托盘与贴图右键菜单；新增 4 项单测验证 BCP-47 映射、单池解析及 5 套语言包 100% 键覆盖率。

### 修复（Fixed）
- **彻底修复开启「全局暂停」后仍能通过快捷键或托盘成功截图的缺陷（`ergonkit-features::settings` / `ergonkit-app` / `ergonkit-platform::win32::tray`）**：
  - 根因定位：原业务设计仅将全局暂停限定在尚未上线的手势/连点器，且主循环 `HostEvent::HotkeyTriggered` 未校验 `global_paused`、暂停期间亦未解绑已注册的系统全局热键；
  - 现改为系统级真暂停：开启「全局暂停」即刻调用 `HotkeyManager::unbind` 释放全部全局热键（不再截获游戏/IDE 的 `F1`/`F3` 等按键）、在热键与托盘分发处叠加防御性拦截，并在托盘右键菜单灰显禁用「普通截图」「快速截图」「剪贴板贴图」；取消暂停后立即自动恢复热键注册。

### 优化（Changed）
- **去除所有选择组件左侧蓝色竖条并优化浅色模式柔和淡蓝色系（`ergonkit-ui::theme` / `ergonkit-ui::widgets`）**：
  - 移除侧边导航项（`draw_nav_item`）与下拉菜单项（`draw_dropdown_popup`）选中时的左侧蓝色条形指示器，改以纯粹柔和淡蓝圆角胶囊背景配主题强调字色呈现清晰选中态；
  - 全面调优浅色模式（`FluentTheme::light`）配色，将窗口底色、侧边栏、卡片底面与描边、按钮/下拉/分段底槽、选中/悬停高光、徽章与滚动条统一提升为更鲜明协调的柔和淡蓝色系，消除原先偏灰白、蓝色过浅的问题。

---

## v1.1.2（2026-12-29）· 小迭代（固定 500×500 置顶设置窗、经典三态深浅色主题、纯原生下拉/滚动条与渲染资源复用）
### 新增（Added）
- **经典三态外观主题切换（`ergonkit-core::common::ThemeMode` / `ergonkit-platform::win32::window_host` / `ergonkit-ui::widgets` / `ergonkit-features::settings`）**：
  - 在「常规」页新增「外观主题」分段选择条（`跟随系统` / `浅色` / `深色`），持久化至 `config.json` 并零延迟即时同步 Win32 沉浸式标题栏（`DWMWA_USE_IMMERSIVE_DARK_MODE`）与 Direct2D 界面配色；跟随系统模式下自动响应 `WM_SETTINGCHANGE`。
- **常规页 GitHub 开源仓库外链入口（`ergonkit-platform::win32::paths::open_url` / `ergonkit-ui::widgets::draw_link_button`）**：
  - 「关于 Ergonkit」卡片去除灰色附加信息，右侧改为纯 Direct2D 矢量外链图标按钮，点击调用默认浏览器安全直达 GitHub 仓库主页。
- **纯 Direct2D 浮动下拉选择框与动态交互式垂直滚动条（`ergonkit-ui::widgets`）**：
  - 新增零额外 HWND 开销的 `draw_dropdown_trigger` / `draw_dropdown_popup` / `DropdownMenuLayout`（自动检测窗口底部越界向上翻转），统一服务于「诊断与日志 · 日志级别」与「常规 · 开机自启」；
  - 新增 `ScrollBarMetrics` 与 `draw_vertical_scrollbar`，支持滚轮滚动与鼠标拖拽滑块（配合 `SetCapture`/`ReleaseCapture` 防脱手），并补充 3 项 UI 几何单测。

### 优化（Changed）
- **设置窗口固定 500×500 DIP 置顶、低内存防波动与极致去噪（`ergonkit-platform::win32::window_host` / `ergonkit-features::settings`）**：
  - 取消最小化/最大化按键与拖拽缩放边框（`WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU`），窗口固定为 `500×500 DIP` 且常驻置顶（`WS_EX_TOPMOST`），将软件 Direct2D 后备缓冲显存/内存占用降低超 50% 并彻底消除拖拽改尺寸导致的专用内存波动；
  - 全面移除页面副标题与所有卡片的灰色附加说明文字；移除「截图与贴图」页的「快捷操作」卡片；将「诊断与日志」的日志级别按钮重构为下拉框，并将「诊断报告与日志」标题及按钮精简为「诊断日志」「导出快照」「日志目录」；
  - 侧边栏宽度由 `196 DIP` 收窄至 `122 DIP`；未正式上线的「鼠标手势（v2.0.0）」「鼠标连点（v3.0.0）」导航项设为不可点击禁用灰态，悬停时显示原生 Windows 禁止指针（`IDC_NO`），可交互控件悬停显示手型指针（`IDC_HAND`）。
- **底层渲染与定时唤醒资源复用优化（`ergonkit-platform::graphics::d2d` / `win32::window_host`）**：
  - 在共享 `TextFormatCache` 内新增可复用 `utf16_scratch` 缓冲，彻底消除设置窗、截图遮罩与贴图悬浮工具栏每次 `draw_text` 产生的临时 `Vec<u16>` 堆分配；
  - 新增 `FluentWindowHandle::set_timer`，仅在停留在「诊断与日志」页时启用 2 秒健康采样定时器，停留在「常规」或「截图与贴图」页时彻底 `KillTimer` 保持 0% 空载唤醒。

### 修复（Fixed）
- **修复设置页滚动边界错误与内容溢出不显示滚动条的问题（`ergonkit-features::settings` / `ergonkit-ui::widgets`）**：
  - 废除原先硬编码 `260.0 DIP` 的固定滚轮上限，改为实时测量当前页精确内容高度并计算 `max_scroll = (content_h - viewport_h).max(0.0)`；内容未超出视口时严格锁定 `scroll_y = 0` 禁止伪滚动且隐藏滚动条，内容超出视口时自动显示可拖拽圆角垂直滚动条。

---

## v1.1.1（2026-12-29）· 小迭代（Snipaste 风格即时 10% 缩放、多屏防出屏自动归位与设置页去噪）
### 优化（Changed）
- **贴图缩放对齐 Snipaste 即时固定 ±10% 步长与零拖影效率优化（`ergonkit-core::screenshot::pin_state` / `ergonkit-features::screenshot::pin_session` / `ergonkit-platform::win32::pin_host`）**：
  - 将滚轮缩放调整为固定每次 `±10%` 增长/减少，完整支持 `10%–500%` 缩放范围（单边硬件防爆安全上限放宽至 `12288 px`，确保 1080p/2K 全屏图亦可直达 `500%`）；
  - 移除中间插值帧，改为硬件 Direct2D 同帧零延迟原子缩放提交，手感如 Snipaste 般干脆跟手且将连续滚轮期间的 GPU/DWM 表面重分配次数降低约 6 倍；
  - 将左上角纯百分比 HUD 定时器优化为 `ZoomHudState`（700 ms 停留期仅 1 次单发定时唤醒，仅最后 90 ms 淡出期 16 ms 刷新，结束后立刻 `KillTimer` 归零 CPU）。
- **设置界面用户视角去噪并保留全部重要调试指标（`ergonkit-features::settings::window`）**：
  - 精简常规、截图与贴图、鼠标手势、鼠标连点 4 个配置页的底层技术术语、营销角标（移除「零 WebView2」「轻量软件 Direct2D」「异步 UI Automation」「DirectComposition 离屏缓冲」等开发者噪音），让配置文案清爽直观；
  - 在「诊断与日志」页完整保留专用内存、私有提交内存、Hook P99 延迟、GDI/USER 句柄数、进程权限与构建号（`build`）、日志级别热切换、诊断快照导出与打开日志目录等全部核心调试信息。

### 修复（Fixed）
- **修复贴图移出屏幕左/上边缘后继续缩小导致整图消失在屏幕外的问题（`ergonkit-core::screenshot::pin_state` / `ergonkit-platform::win32::pin_host`）**：
  - 缩小时逐块校验贴图与全部在线显示器的安全可见交集（`>= 32 px`，完整兼容负坐标副屏、顶部任务栏及异形分辨率多屏虚拟空洞）；
  - 一旦因缩小即将脱离所有屏幕可见区，立即通过 `set_geometry_atomic` 将图片左上角锚点单帧原子归位至缩小前所在显示器的工作区左上角，同时跨屏缩小时若仍在另一屏清晰可见则绝不误重置；补充 5 项纯逻辑单测覆盖全多屏拓扑。

---

## v1.1.0（2026-12-29）· 中迭代（贴图丝滑硬件缩放、平滑采样防高亮、四分区右键菜单与便携目录打包）
### 新增（Added）
- **贴图左上角固定锚点丝滑缩放动画与纯百分比 HUD（`ergonkit-core::screenshot::pin_state` / `ergonkit-platform::win32::pin_host` / `ergonkit-features::screenshot::pin_session`）**：
  - 新增 `ZoomAnimator` 纯逻辑缓动插值器（对齐 `MotionConfig` ~90 ms 三次缓出、对数 `×1.12` 等比步进与 `100%` 磁吸、单边 `4096 px` / `16 MP` 渲染面积防爆保护），缩放全过程严格锁定左上角锚点不漂移；
  - 新增左上角纯百分比缩放角标（如 `125%`），停止缩放后停留 `700 ms` 并按 `90 ms` 淡出，随即 `KillTimer` 归零空载 CPU，且绝不污染复制/保存导出图。
- **贴图四分区二级右键菜单、轮廓边框开关与「关闭暂存 / 销毁释放」双机制（`ergonkit-platform::win32::pin_host` / `tray` / `ergonkit-features::screenshot::pin_manager`）**：
  - 贴图右键菜单重构为四分区结构：①「复制 / 另存为」；②「工具栏 / 轮廓 / 缩放（33%/50%/100%/200%/当前缩放率/重置）/ 透明度（33%/66%/100%/当前透明度/重置）」；③「关闭 / 销毁」；④「原图像素 `W×H`（二级子菜单展示原始像素、当前显示、屏幕坐标、透明度、轮廓状态、标注数、像素格式与底图内存占用）」，所有二级 `MF_POPUP` 句柄严格移交父 `OwnedMenu` 零泄露；
  - 新增「轮廓」一键显示/隐藏双层细边框开关；「关闭」（含双击/`Esc`）销毁窗口与渲染目标并将 `ClosedPinSnapshot` 暂存以支持托盘菜单「恢复已关闭的贴图」，「销毁」彻底清空像素与标注永久释放。
- **模块化本地数据目录底座与绿色便携 ZIP 打包脚本（`ergonkit-platform::win32::paths` / `scripts/package-portable.ps1`）**：
  - `AppPaths` 正式纳入 `data/pins/` 目录并加入同级目录可写探测（便携/可写安装目录自包含 `config.json` + `logs/` + `data/pins/`，只读目录安全回退 `%LOCALAPPDATA%\Ergonkit`）；
  - 新增 `scripts/package-portable.ps1` 一键生成包含 `.portable`、`logs/`、`data/pins/` 与说明文档的绿色便携 ZIP 压缩包。

### 优化（Changed）
- **贴图渲染管线升级硬件优先 Direct2D 与同帧原子刷新，彻底消除缩放卡顿与宽高错拍（`ergonkit-platform::win32::pin_host`）**：
  - 切换为 `D2D1_RENDER_TARGET_TYPE_DEFAULT`（硬件 GPU 优先，异常环境自动降级软件，并内置设备丢失自愈重建）+ `D2D1_PRESENT_OPTIONS_IMMEDIATELY`；
  - 采用 `SetWindowPos(SWP_NOMOVE | SWP_NOREDRAW)` + 同步 `RedrawWindow(RDW_INVALIDATE | RDW_UPDATENOW | RDW_NOERASE)` 同帧原子提交，彻底根治缩放“先放宽再放高”撕裂感；
  - 动态按需管理 `WS_EX_LAYERED`（仅透明度 `< 100%` 时启用，`100%` 自动剥离），消除 DWM 冗余分层重定向大位图开销。
- **移除贴图鼠标穿透功能与全部冗余代码（全工作区）**：
  - 彻底清理 `PinTransformState`、`pin_host`、`pin_session`、`pin_manager`、`tray`、`window_host`、`main` 中的鼠标穿透状态与菜单入口。
- **更新中长期里程碑规划（`.docs/PRD_v1.0.md` / `ergonkit-features::settings`）**：
  - 调整迭代路线图：全局鼠标手势定档 `v2.0.0`，高精度鼠标连点器定档 `v3.0.0`。

### 修复（Fixed）
- **修复贴图放大至整数倍/最大倍率时出现 ClearType 彩色像素块高亮问题（`ergonkit-platform::win32::pin_host`）**：
  - 移除 `scale >= 200 && % 100 == 0` 强制切换 `NEAREST_NEIGHBOR` 的突变逻辑，全程统一 `D2D1_BITMAP_INTERPOLATION_MODE_LINEAR` 平滑滤波采样，消除 ClearType 亚像素彩边炸裂高亮与缩放闪烁。

---

## v1.0.2（2026-12-29）· 小迭代（快速截图模式、贴图共享图像处理工具栏与截图热键自定义捕获）
### 新增（Added）
- **普通截图 / 快速截图双模式与原位快速贴图衔接（`ergonkit-core::screenshot::CaptureMode` / `ergonkit-features::screenshot::session` / `pin_manager`）**：
  - 新增 `CaptureMode::Quick` 快速截图模式（默认热键 `Shift+F1`，托盘与设置页均提供独立入口）：完整保留窗口与异步 UIA 智能吸附及 `11×11` 放大镜拾色（绿色视觉角标区分普通截图），框选松手或单击吸附窗口瞬间直接裁切写入剪贴板（`CF_DIBV5` + `PNG`）并关闭遮罩释放全屏内存；
  - 结合 `clipboard_sequence_number()` 记录刚复制到剪贴板的选区坐标，紧接着触发「贴图」热键且剪贴板内容未变时优先在原选区位置原位贴图（重复触发递增 `+24 px` 错开），实现 Snipaste 级无缝快速贴图体验。
- **抽象共享图像处理工具栏与桌面贴图右键「显示工具栏」标注编辑（`ergonkit-core::screenshot::editor` / `toolbar_model` / `ergonkit-ui::widgets::toolbar` / `ergonkit-platform::win32::toolbar_host` / `pin_host` / `ergonkit-features::screenshot::pin_session`）**：
  - 将 7 类标注绘制状态机、文字输入与单调递增 `mosaic_revision` 抽象为纯领域 `AnnotationEditor`，将双模式（`Screenshot` / `PinEdit`）防出屏布局与命中测试抽象为 `ToolbarLayout`，在 `ergonkit-ui` 实现面向 `Canvas2D` 的共享绘制器 `paint_annotation_toolbar`；
  - 新增零 D3D11 常驻开销的独立透明分层浮动工具栏宿主 `FloatingToolbarWindow`（软件 WIC 32bppPBGRA + `UpdateLayeredWindow` + `WS_EX_NOACTIVATE`，逐像素抗锯齿圆角、透明缝隙穿透且不抢贴图键盘焦点）；
  - 重构贴图窗口为 `PinWindowDelegate` 代理架构，右键菜单顶部新增勾选式「显示工具栏」；展开后工具栏出现在贴图下方并随拖拽/缩放/跨屏 DPI 自动跟随与防出屏翻转，支持 7 类非破坏性标注（按原图 1:1 坐标经 Direct2D 缩放矩阵无损渲染，收起工具栏仅销毁浮窗而保留标注，复制与保存自动高清合成）。
- **截图 / 快速截图 / 贴图三项全局热键自定义捕获与即时生效（`ergonkit-core::common::config` / `ergonkit-platform::win32::hotkey` / `window_host` / `ergonkit-ui::widgets` / `ergonkit-features::settings`）**：
  - 配置 Schema 无损升级至 `v2`（兼容迁移 `v0`/`v1` 老配置），新增 `quick_capture_hotkey`、扩展虚拟键名映射、`HotkeySpec::validate_binding` 与 `AppConfig::find_hotkey_conflict` 应用内冲突校验；
  - 设置窗透传 `WM_KEYDOWN` / `WM_SYSKEYDOWN`（支持 `Alt` 组合无蜂鸣）与 `WM_KILLFOCUS`，新增原生 Fluent `draw_hotkey_recorder` 捕获控件；录制期通过 `HotkeyManager::suspend_all()` 临时挂起全局热键防止自触发，捕获后即时校验系统占用（`probe_os_available`）、原子落盘并通过主线程 `HostControlHandle` 立即重绑热键与刷新托盘右键菜单快捷键文案。

### 优化（Changed）
- **消除截图启动瞬间的全屏位图冗余拷贝与重复字体分配（`ergonkit-platform::win32::overlay_host` / `graphics::d2d` / `ergonkit-features::screenshot::session`）**：
  - `OverlayWindowDelegate::frozen_image()` 改为只读借用上传全屏底图，消除每次抓屏时额外的整屏 `BgraImage::clone()` 峰值内存占用；
  - 抽取 `TextFormatCache` 与 `D2dRtCanvas` 供设置窗、截图遮罩与浮动工具栏共享复用，消除每帧重复创建 `IDWriteTextFormat` 开销。
- **动态匹配普通截图遮罩内的自定义贴图热键（`ergonkit-features::screenshot::session`）**：
  - 锁定选区时改为匹配用户配置的 `pin_hotkey`（不再硬编码 `VK_F3`），实现全链路快捷键一致。

### 修复（Fixed）
- **修复马赛克预览缓存在撤销后重画同数量马赛克时可能未失效的隐患（`ergonkit-core::screenshot::editor`）**：
  - 由单调递增 `mosaic_revision` 精确追踪马赛克变更，彻底避免按数量比对导致的陈旧缓存命中。

---

## v1.0.1（2026-12-28）· 小迭代（修复截屏首帧黑屏与优化抓屏延迟）
### 修复（Fixed）
- **修复 DXGI Desktop Duplication 首帧空纹理导致截屏黑屏（`ergonkit-platform::graphics::capture_dxgi`）**：
  - 新建 `IDXGIOutputDuplication` 会话时，首帧 `AcquireNextFrame` 常仅返回鼠标光标元数据（`LastPresentTime == 0`），此时桌面纹理未填充而全黑；现严格校验 `LastPresentTime != 0` 并自动跳过空帧重试，仍无新画面时毫秒级无感回退 GDI 抓屏；
  - 新增 `live_capture_produces_non_black_desktop_pixels` 实机像素非黑回归单测，彻底杜绝黑屏回归。

### 优化（Changed）
- **常规 SDR 桌面极速抓屏与零显卡驱动常驻（`ergonkit-platform::graphics::capture_dxgi`）**：
  - 先以 `< 1 ms` 只读探测 `IDXGIOutput6::GetDesc1().ColorSpace` 判断是否存在 HDR 输出：存在 HDR 输出时启用 DXGI + 色调映射防发灰过曝；全为常规 SDR 显示器时直接走 `CreateDIBSection + BitBlt`，将双屏抓屏耗时从 ~80 ms 压缩至 `< 30 ms` 并避免每次截图拉起 D3D11 显卡驱动。

---

## v1.0.0（2026-12-28）· 大迭代（里程碑一：极速截图、轻量标注与桌面贴图全闭环）
### 新增（Added）
- **多屏负坐标图像缓冲、选区吸附与标注状态机（`ergonkit-core::screenshot`）**：
  - 落地 `BgraImage`（副屏负坐标虚拟桌面拼接、无损裁切、像素 RGB/`#HEX` 拾取、网格均值不可逆马赛克与 IEEE-754 `f16` scRGB HDR→SDR 色调映射）；
  - 落地 `SelectionModel`（子控件最小面积优先吸附、单点锁定窗口、自由框选、8 方向控制柄缩放、方向键/`Shift+方向键` `1 px` 微调及工具栏/放大镜防出屏自动翻转算法）；
  - 落地 `AnnotationTool`（矩形、椭圆、燕尾箭头、自由画笔、马赛克、自动递增序号气泡、文字共 7 类高频工具）、6 色调色板、3 档粗细与 `UndoRedoStack`（`Ctrl+Z`/`Ctrl+Y` 撤销重做并自动回退序号计数），以及 `PinTransformState`（`10%–500%` 锚点无漂移缩放、`20%–100%` 透明度与穿透态），全量 23 项纯逻辑单元测试通过。
- **DXGI+HDR+GDI 极速抓屏、窗口/UIA 双阶探测与剪贴板双格式直发（`ergonkit-platform::graphics`）**：
  - 实现按需逐输出 `IDXGIOutput1::DuplicateOutput` 捕获（兼容 `B8G8R8A8_UNORM`、`R16G16B16A16_FLOAT` HDR 与 `R10G10B10A2`，抓屏完毕即刻释放 `OutputDuplication` 并调用 `IDXGIDevice3::Trim()` 绝不后台常驻占独显），遇静止帧短超时、混合显卡或 RDP 会话毫秒级无感自动降级 `GdiFallbackCapturer`（`CreateDIBSection` + `BitBlt`）；
  - 实现 `snapshot_visible_window_bounds`（`EnumWindows` + `DWMWA_CLOAKED` + `DWMWA_EXTENDED_FRAME_BOUNDS` 剔除阴影同步快扫）与 `AsyncUiaProber` 后台独立线程异步探测光标下 UI Automation 子控件矩形；
  - 实现 `compose_selection_image`（WIC + Direct2D 离屏 1:1 合成标注与马赛克）、`write_image_to_clipboard`（`CF_DIBV5` 自底向上 + WIC `"PNG"` 双格式直发，兼容微信/飞书/钉钉/浏览器/图像软件）、`read_image_from_clipboard`（解码剪贴板 PNG/DIB 供 `F3` 贴图）与 `prompt_and_save_png` 原生另存为对话框。
- **全虚拟桌面冻结遮罩、悬浮工具栏与无边框置顶桌面贴图（`ergonkit-platform::win32` / `ergonkit-features::screenshot` / `ergonkit-app`）**：
  - 落地 `ScreenshotCoordinator`、全虚拟桌面遮罩 `OverlayWindow`、`11×11` 最近邻像素放大镜（按 `C` 复制 `#HEX` 色值）与自适应屏幕 DPI 的 `AnnotationToolbar`；双击选区、`Enter` 或点击「完成」固定复制剪贴板并退出，点击「贴图」或按 `F3` 像素级原位生成桌面贴图，退出即释放全屏位图并修剪工作集；
  - 落地 `PinWindowManager` 与 `WS_EX_TOPMOST | WS_EX_LAYERED` 无边框贴图窗（支持拖拽、滚轮缩放、`Ctrl+滚轮` 透明度、右键菜单、双击/`Esc` 关闭及 `WS_EX_TRANSPARENT` 鼠标穿透），并在系统托盘菜单与设置页同步接入「立即截图 (F1)」「剪贴板贴图 (F3)」「解除全部贴图鼠标穿透」与「关闭全部桌面贴图」入口。

### 优化（Changed）
- **诊断面板内存口径与 Windows 任务管理器对齐（`ergonkit-platform::diagnostics::sample_resource_health` / `SettingsWindow`）**：
  - 基于 `PROCESS_MEMORY_COUNTERS_EX2` 精确采集进程独占物理页（`PrivateWorkingSetSize`），将诊断页第 1 张健康卡片主值对齐为与任务管理器「进程」页一致的专用工作集，副标题同步展示含系统共享 DLL 的总工作集。

---

## v0.1.1（2026-12-28）· 小迭代（设置窗低内存渲染与界面打磨）
### 优化（Changed）
- **设置窗切换轻量纯软件 Direct2D 管线与资源缓存（`ergonkit-platform::graphics::D2dWindowSurface`）**：
  - 将设置窗渲染器由硬件 `D3D11 + DXGI SwapChain + DirectComposition` 重构为纯软件 `ID2D1HwndRenderTarget(D2D1_RENDER_TARGET_TYPE_SOFTWARE)`，彻底避免打开轻量设置页时加载几十 MB 显卡用户态 3D 驱动 DLL；
  - 预分配并复用单支 `ID2D1SolidColorBrush`（通过 `SetColor` 原地切换）与按样式键去重的 `IDWriteTextFormat` 缓存表，消除每帧与 2 秒定时刷新时的重复 COM 分配和内存漂移。
- **暗色主题视觉对比度优化（`ergonkit-ui::theme::FluentTheme` / `ergonkit-platform::win32::window_host`）**：
  - 保留 Win11 沉浸暗色标题栏与系统圆角，客户区采用高对比度深色不透明 Fluent 2 面板并提升次级文案亮度，解决失焦态浅灰底导致副标题与版本号发灰难辨的问题。

### 修复（Fixed）
- **修复设置卡片多按钮区域遮挡左侧说明文案（`ergonkit-ui::widgets::draw_setting_card_with_reserve` / `ergonkit-features::settings::window`）**：
  - 新增支持自定义右侧预留宽度的卡片绘制接口，为「诊断快照与本地日志目录」（272 DIP）、「异步日志级别热切换」（236 DIP）与双快捷键卡片精确预留右侧控件空间，彻底消除文字与按钮重叠。

---

## v0.1.0（2026-12-28）· 中迭代（架构底座）
### 新增（Added）
- **PE 资源与 `PerMonitorV2` 清单自动嵌入（`crates/ergonkit-app/build.rs`）**：
  - 零外部构建依赖读取根目录 `Cargo.toml` 的 `version` 与 `version_code`，自动同步写入 `PerMonitorV2` 清单、PE `VS_VERSION_INFO` 与多尺寸（16×16 / 32×32）Fluent 应用图标并调用 `rc.exe` 链接进 `Ergonkit.exe`。
- **纯领域逻辑底座与单元测试（`crates/ergonkit-core`）**：
  - 落地强类型虚拟桌面坐标与混合 DPI 换算（`PhysicalPoint` / `PhysicalRect` / `DipRect` / `MonitorInfo`，完整支持副屏负坐标）、可注入确定性时钟 `Clock` / `FakeClock`、结构化错误 `ErgonError`、配置模型与无损迁移器 `AppConfig` / `ConfigMigrator`、栈上定长零堆分配日志模型 `LogRecord`、无锁对数分桶直方图 `LatencyHistogram`、连续 3 次单调净增句柄泄露判定器 `HandleLeakDetector` 及全局动效常量 `MotionConfig`，全量 14 项纯逻辑单测通过。
- **Windows 系统、图形与三维度观测平台底座（`crates/ergonkit-platform`）**：
  - 实现全 RAII 托管句柄守卫（`OwnedHandle` / `OwnedIcon` / `OwnedMenu` / `OwnedHook` / `ComGuard`）、`SingleInstanceGuard` 单实例互斥与重复启动唤醒、`AppPaths` 开发/便携/标准目录解析与 `MoveFileExW` 原子落盘（损坏配置自动备份自愈）、`HotkeyManager` 全局热键差量重绑与冲突检测、`TrayHost` 系统托盘（含顶层一键「全局暂停」菜单与 `TaskbarCreated` 自动重建）；
  - 落地 `AsyncLogger` 无锁有界通道独立低优先级刷盘线程（`.logs/ergonkit_YYYYMMDD.log`，5 MB × 5 轮转，日志级别原子热切换，Panic 先 `emergency_unhook_all()` 解钩再写崩溃报告）、`sample_resource_health()` 内存/句柄采样与 `export_diagnostics_snapshot()` 一键诊断快照导出；
  - 落地 `D2dWindowSurface`（D3D11 + Direct2D 1.1 + DirectWrite + DirectComposition 透明合成管线，支持 Win11 Mica 与 Win10 纯色降级，关窗 `Drop` 即触发 `IDXGIDevice3::Trim()` 归还显存）。
- **纯原生 Fluent 微控件与按需设置窗（`crates/ergonkit-ui` / `crates/ergonkit-features` / `crates/ergonkit-app`）**：
  - 在 `ergonkit-ui`、`ergonkit-features` 与 `ergonkit-app` 全部启用 `#![forbid(unsafe_code)]`，将全仓库 `unsafe` 严格收敛于 `ergonkit-platform`；
  - 实现自动跟随系统深浅色与 Win11 Mica 的按需原生设置窗口 `SettingsWindow`（5 栏导航：常规 / 截图与贴图 / 鼠标手势 / 鼠标连点 / 诊断与日志），提供 5 项实时健康卡片、日志级别热切换、一键导出诊断快照与关窗资源回收泄露核验。

### 优化（Changed）
- **产物门禁脚本兼容自定义 MSVC 路径（`scripts/verify-artifacts.ps1`）**：
  - 优先从 `PATH` 通过 `Get-Command dumpbin.exe` 定位 `dumpbin.exe`，缺失时再回退 `vswhere.exe`，确保 PE 导入表零外部 DLL 校验在便携/自定义工具链下切实执行。
- **同步锁定已确认产品决策（`.docs/PRD_v1.0.md` / `.docs/project/*.md` / `AGENTS.md`）**：
  - 明确托盘顶层全局暂停开关、截图完成固定复制剪贴板并退出、鼠标手势右键滚轮快捷扩展（切标签/调音量）、连点器迷你条仅运行期浮现及诊断页 5 项健康卡片方案，并修正文档中旧产物路径。

---

## v0.0.1（2026-12-27）· 小迭代（架构初始化）
### 新增（Added）
- **确定纯原生 Rust 架构选型与单进程零依赖交付路线（`Cargo.toml` / `.cargo/config.toml`）**：
  - 确立 100% 纯原生 Rust（`windows` crate + `+crt-static` 静态 CRT）技术栈，彻底排除 WebView2/Chromium 与外部运行时，目标产出绿色单文件 `Ergonkit.exe`；
  - 搭建 5-Crate 物理分层 Cargo Workspace 骨架：`ergonkit-core`（纯领域内核，`#![forbid(unsafe_code)]`）、`ergonkit-platform`（Win32/DXGI/Direct2D/Hook 适配层）、`ergonkit-ui`（Win11 Mica + Direct2D Fluent 微控件内核）、`ergonkit-features`（截图贴图/手势/连点/设置业务编排）与 `ergonkit-app`（应用入口与清单资源绑定）。
- **建立完整工程治理与分迭代文档体系（`AGENTS.md` / `.docs/` / `.logs/`）**：
  - 落地项目速查手册 [AGENTS.md](../AGENTS.md) 与强制开发规范 [.docs/code_regular.md](code_regular.md)（涵盖 SemVer、倒序 Changelog、中文 Rustdoc、内存与钩子安全红线、PE 产物校验门禁与两段式本地 Git 提交）；
  - 完成首版产品需求与技术架构文档 [.docs/PRD_v1.0.md](PRD_v1.0.md)（含 `v0.1.0` → `v1.3.0` 分迭代路线图）及 `.docs/project/` 下 5 份业务域活文档；
  - 建立 `.logs/` 诊断日志目录规范（无锁异步环形缓冲写盘、5 MB 滚动轮转、性能直方图、句柄/内存安全审计与崩溃保护）。
- **预置 Windows DPI 清单与发布校验门禁脚本（`assets/manifests/ergonkit.manifest` / `scripts/verify-artifacts.ps1`）**：
  - 预置 `PerMonitorV2` 高 DPI 感知与 Windows 10/11 兼容清单；
  - 编写 `verify-artifacts.ps1` 自动化校验 PE `FileVersion`/`ProductVersion`、清单嵌入、零外部 DLL 依赖（禁止 `VCRUNTIME140.dll`/`WebView2Loader.dll`）与 SHA-256 摘要。
