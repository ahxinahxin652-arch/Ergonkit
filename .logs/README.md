# Ergonkit 运行日志与诊断快照目录（`.logs/`）

> 本目录用于存放开发与联调期间产出的本地运行日志、性能剖析告警、一键导出的系统诊断快照以及崩溃兜底记录。所有动态生成的 `.log` / `.txt` / `.dmp` 文件均已在 `.gitignore` 中屏蔽，禁止将个人运行日志提交至 Git 仓库。

---

## 一、文件命名规范

| 文件模式 | 用途 | 生成时机与保留策略 |
| :--- | :--- | :--- |
| `ergonkit_YYYYMMDD.log` | 日常结构化异步运行日志 | 启动后按需写入；单文件上限 `5 MB`，自动轮转为 `.log.1` ~ `.log.5`（最多保留 5 份） |
| `ergonkit_diagnostics_YYYYMMDD_HHMMSS.txt` | 一键导出的全维度诊断快照（对标 Nuntia 诊断报告） | 用户在设置页「诊断与日志」点击导出，或通过托盘诊断入口触发 |
| `ergonkit_crash_YYYYMMDD_HHMMSS.log` | 未捕获 Panic / 异常崩溃文本现场 | Panic Hook 先强制执行 `UnhookWindowsHookEx` 解锁鼠标后同步落盘 |
| `ergonkit_crash_YYYYMMDD_HHMMSS.dmp` | 可选 MiniDump（仅 Debug / 排障模式） | 捕获未处理 SEH 异常时生成 |

---

## 二、结构化日志单行格式

```text
YYYY-MM-DD HH:MM:SS.mmm [LEVEL] [T:TID] [DOMAIN] key1=val1 key2=val2 ...
```

- **日志级别**：`TRACE` / `DEBUG` / `INFO` / `WARN` / `ERROR`（默认 `INFO`，支持设置页热切换为 `DEBUG` / `TRACE` 无需重启）。
- **8 个标准业务域 Tag**：
  - `[APP]`：启动/退出、单实例互斥、托盘菜单、休眠/锁屏/显示拓扑自愈
  - `[HOOK]`：低级钩子注册/卸载、回调 P50/P95/P99 周期聚合、超 `500 µs` 慢回调告警、丢弃计数
  - `[CAPTURE]`：DXGI 抓屏耗时、HDR 色调映射、DXGI→GDI 降级事件、窗口探测耗时
  - `[PIN]`：贴图创建/缩放/透明度/穿透切换与销毁
  - `[GESTURE]`：状态机跃迁（`Idle→Pending→Active→Dispatched`）、右键回放、黑名单命中、动作执行
  - `[CLICKER]`：连点启停、目标间隔与实际漂移统计、急停触发原因
  - `[CONFIG]`：配置加载、Schema 迁移、原子落盘与热更新校验
  - `[UI]`：原生设置窗/工具栏打开耗时、关闭释放确认、`DXGI Trim` 与内存/GDI/USER 句柄前后差值

---

## 三、三维度调试覆盖清单

1. **性能问题调试**：
   - `capture_ms` / `frame_ms` / `hook_p99_us` / `clicker_drift_us` 周期统计；
   - 慢操作自动升格 `WARN`（Hook 单次 `> 500 µs`、抓屏 `> 80 ms`、设置窗打开 `> 50 ms`）。
2. **业务逻辑调试**：
   - 完整追踪状态机跃迁、黑名单进程命中、`UIPI_ELEVATED_TARGET` 提权窗口拦截提示。
3. **内存与句柄安全调试**：
   - 每分钟低频采样 + 每次关闭截图遮罩/设置窗后自动记录：`working_set_kb`、`private_bytes_kb`、`gdi_objects`、`user_objects`、`handle_count`；
   - 连续多次开关后句柄单调净增触发 `ERROR` 疑似泄露告警。
