# 全局鼠标手势域（Mouse Gesture）

## 业务职责与边界

- **负责**：鼠标手势触发键监控与死区判定、普通右键点击零吞噬原样回放、手势轨迹降采样与方向折线识别（支持单段及任意组合折线）、「右键按住 + 滚轮上下滚动」快捷扩展手势（切标签页/调音量等）、DirectComposition 抗锯齿尾迹与实时动作 HUD 渲染、分应用规则与进程黑名单匹配，以及手势动作执行（组合快捷键、窗口管理、系统音量调节、联动 Ergonkit 内置指令）。
- **不负责**：低级钩子线程底层托管与前景进程缓存维护（`win32-hooks-system`）、连点器节拍控制（`auto-clicker`）及具体截图绘制实现（`screenshot-pin`）。

## 关键入口与核心数据模型

- **纯逻辑层（`crates/ergonkit-core/src/gesture/`）**：
  - `recognizer.rs`：`GestureRecognizer`、`Direction`（`Up`/`Down`/`Left`/`Right`）、`GestureSequence`（如 `DownRight`）、死区阈值（默认 `8 px`）与分段最小步长/角度容差算法（防抖动误判）
  - `rules.rs`：`GestureRuleEngine`、`GestureBinding`、`WheelGestureBinding`（右键按住 + 滚轮上/下映射）、`GestureAction`（`SendKeys` / `WindowCommand` / `VolumeControl` / `InternalCommand`）、`AppFilter`（支持进程名不区分大小写匹配、全屏自动静默策略）
  - `state.rs`：`GestureSessionState`（`Idle` / `Pending` / `Active` / `WheelConsumed` / `Cancelled`）状态机
- **业务编排层（`crates/ergonkit-features/src/gesture/`）**：
  - `controller.rs`：`GestureController`（消费无锁 SPSC 原始鼠标事件、仲裁放行与回放、状态跃迁记入 `[GESTURE]` 日志）
  - `trail_overlay.rs`：`GestureTrailOverlay`（`WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOPMOST` DirectComposition 覆盖层，平滑绘制发光轨迹线 + 动作 HUD 胶囊，空闲即隐藏释放）
  - `action_executor.rs`：`ActionExecutor`（执行窗口最小化/最大化/关闭/置顶、经 `InputSynthesizer` 合成快捷键、或发内部消息触发截图/连点）

## 核心状态流转与跨组件链路

1. **按下进入待定态（`Idle → Pending`）**：
   - 收到触发键按下（默认 `WM_RBUTTONDOWN`）→ Hook 线程读取 `ForegroundTracker` 原子快照；若命中黑名单、独占全屏游戏或存在活动截图会话，直接透传放行；
   - 否则记录物理锚点 `(x0, y0)`、进入 `Pending` 并暂吞本次 Down 事件。
2. **分支 A — 普通右键零损回放（`Pending → Idle`）**：
   - 在移动距离 `< 死区阈值` 且未超长按取消阈值前收到 `WM_RBUTTONUP` → 判定为用户普通右键点击；
   - 立即退出 `Pending`，异步通过 `InputSynthesizer::replay_right_click(x, y)`（携带 `ERGONKIT_INJECTED_TAG`）还原完整按下+抬起事件，原生右键菜单完美弹出。
3. **分支 B — 手势激活与实时渲染（`Pending → Active → Idle`）**：
   - 移动距离达到死区阈值 → 跃迁为 `Active` → 显示 `GestureTrailOverlay` 实时渲染轨迹；
   - 每次 `GestureRecognizer` 输出的候选折线发生变化时，实时查 `GestureRuleEngine` 更新 HUD 动作文案（如 `↓→ · 关闭标签页`；无匹配时显示简洁虚线/取消态）；
   - 若拖回起点取消或按 `ESC`/左键中止 → 跃迁 `Cancelled` 隐藏尾迹，不执行任何动作；
   - 正常松开触发键 → 吞掉 Up 事件 → 隐藏尾迹并释放绘制缓冲 → 由 `ActionExecutor` 执行最终动作并记录结构化 `[GESTURE]` 日志。
4. **分支 C — 右键滚轮快捷扩展（`Pending/Active → WheelConsumed → Idle`）**：
   - 在触发键按住期间收到 `WM_MOUSEWHEEL`（上滚/下滚）→ 吞掉该滚轮事件并跃迁至 `WheelConsumed`（若正在绘制轨迹则立即隐藏），实时触发配置的滚轮扩展动作（支持切换浏览器标签页 `Ctrl+Tab`/`Ctrl+Shift+Tab`、调节系统音量等）并在 HUD 短暂提示；
   - 支持按住期间连续滚动多次触发，松开触发键后直接吞掉 Up 事件回到 `Idle`，不再回放普通右键菜单。

## 特殊约束、边界条件与耦合点

- **零吞噬与防递归双保险**：右键回放与手势输出的 `SendInput` 均携带 `ERGONKIT_INJECTED_TAG`，确保回放右键不会被自身钩子再次吞掉形成无限循环。
- **黑名单与游戏/专业软件保护**：默认预置常见防冲突策略——检测到全屏独占应用（匹配前景窗矩形覆盖整块显示器且无边框）或内置黑名单（如 `mstsc.exe`、`blender.exe`、`AutoCAD` 等）时零延迟静默放行，用户可在设置页自由增删。
- **拖拽兼容与手势超时保护**：右键按下原地静止超过设定长按阈值（可选，如 `600 ms`）未移动时自动退化为原生右键按住拖拽（兼容部分软件右键拖选功能）。
- **低显存尾迹渲染**：`GestureTrailOverlay` 仅覆盖当前活跃光标所在显示器（支持跨屏动态扩展），手势结束遵循 `MotionConfig` 快速淡出（`~90 ms`）后即刻隐藏并释放离屏表面。

## 已确认产品决策

1. **触发键与基础预设**：默认触发键定为 **鼠标右键**；基础方向预设（`↓` 回车、`←`/`→` 后退/前进、`↓→` 关闭标签页 `Ctrl+W`、`↑←` 恢复标签页 `Ctrl+Shift+T`、`↑` 窗口最大化、`↓←` 窗口最小化）**先暂定**，后续在开发与体验阶段按需增减调整。
2. **右键滚轮扩展手势**：确认新增支持「右键按住 + 滚轮上下滚动」快捷扩展手势，覆盖切换标签页（`Ctrl+Tab` / `Ctrl+Shift+Tab`）与调节系统音量等高频场景。
