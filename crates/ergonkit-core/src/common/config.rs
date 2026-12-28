//! 全局应用配置 Schema、校验与向前无损迁移
//!
//! @description 定义 config.json 的强类型配置模型与 ConfigMigrator，覆盖常规、截图贴图、鼠标手势、连点器与日志设置，确保老版本配置无损升级
//! @author Ahxin
//! @date 2026-12-28

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::error::{ErgonError, ErgonResult};
use super::log_model::LogLevel;

/// 当前配置 Schema 最新版本号
pub const CURRENT_SCHEMA_VERSION: u32 = 1;

/// 连点器默认安全最小间隔（毫秒，100 CPS）
pub const CLICKER_SAFE_MIN_INTERVAL_MS: u32 = 10;

/// 开机自启权限模式
///
/// @description 默认标准用户权限（免 UAC 弹窗），按需支持通过任务计划程序提权自启
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AutostartMode {
    /// 不随系统自启
    #[default]
    Disabled,
    /// 标准用户权限自启（HKCU Run，免 UAC）
    StandardUser,
    /// 管理员提权自启（Windows 任务计划 HIGHEST）
    ElevatedTask,
}

/// 全局热键描述模型（修饰键位掩码 + Win32 虚拟键码）
///
/// @description 脱离 Win32 头文件定义独立修饰键位标，方便配置持久化与纯逻辑校验
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeySpec {
    /// 是否包含 Alt 修饰键
    pub alt: bool,
    /// 是否包含 Ctrl 修饰键
    pub ctrl: bool,
    /// 是否包含 Shift 修饰键
    pub shift: bool,
    /// 是否包含 Win 修饰键
    pub win: bool,
    /// Win32 虚拟键码（如 VK_F1 = 0x70, VK_F3 = 0x72, VK_F8 = 0x77）
    pub vk: u32,
}

impl HotkeySpec {
    pub const fn key_only(vk: u32) -> Self {
        Self {
            alt: false,
            ctrl: false,
            shift: false,
            win: false,
            vk,
        }
    }

    /// 格式化为人类可读快捷键文本（如 `Ctrl+Shift+A` 或 `F1`）
    pub fn display_label(self) -> String {
        let mut parts: Vec<String> = Vec::with_capacity(5);
        if self.ctrl {
            parts.push(String::from("Ctrl"));
        }
        if self.alt {
            parts.push(String::from("Alt"));
        }
        if self.shift {
            parts.push(String::from("Shift"));
        }
        if self.win {
            parts.push(String::from("Win"));
        }
        parts.push(vk_display_name(self.vk));
        parts.join("+")
    }
}

/// 将常见 Win32 虚拟键码转换为显示文本
pub fn vk_display_name(vk: u32) -> String {
    match vk {
        0x70..=0x7B => format!("F{}", vk - 0x6F),
        0x30..=0x39 => format!("{}", (vk as u8) as char),
        0x41..=0x5A => format!("{}", (vk as u8) as char),
        0x1B => String::from("Esc"),
        0x0D => String::from("Enter"),
        0x20 => String::from("Space"),
        0x2C => String::from("PrtSc"),
        other => format!("VK(0x{other:02X})"),
    }
}

/// 常规设置域
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    /// 开机自启模式（默认禁用，启用时默认标准用户权限）
    pub autostart: AutostartMode,
    /// 启动时是否默认全局暂停手势与连点器
    pub global_paused: bool,
    /// 是否优先使用便携目录保存配置与日志
    pub prefer_portable: bool,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            autostart: AutostartMode::Disabled,
            global_paused: false,
            prefer_portable: true,
        }
    }
}

/// 截图与桌面贴图配置域
///
/// @description 遵循已确认产品决策：双击选区与 Enter 固定复制到剪贴板并退出，不提供直接贴图或自动保存副本改配项
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScreenshotConfig {
    /// 截图模块总开关
    pub enabled: bool,
    /// 截图触发热键（默认 F1 = 0x70）
    pub capture_hotkey: HotkeySpec,
    /// 剪贴板贴图热键（默认 F3 = 0x72）
    pub pin_hotkey: HotkeySpec,
    /// 是否开启窗口与 UI 控件边界智能吸附
    pub smart_window_snap: bool,
}

impl Default for ScreenshotConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            capture_hotkey: HotkeySpec::key_only(0x70),
            pin_hotkey: HotkeySpec::key_only(0x72),
            smart_window_snap: true,
        }
    }
}

/// 右键按住 + 滚轮快捷扩展动作
///
/// @description 已确认扩展交互：按住右键滚动滚轮可切换标签页或调节系统音量
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WheelGestureAction {
    /// 关闭右键滚轮扩展
    Disabled,
    /// 切换浏览器/编辑器标签页（Ctrl+Shift+Tab / Ctrl+Tab）
    #[default]
    SwitchTabs,
    /// 调节系统音量（音量增/减）
    VolumeControl,
}

/// 全局鼠标手势配置域
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GestureConfig {
    /// 手势模块总开关
    pub enabled: bool,
    /// 右键触发死区像素阈值（默认 8 px，合法范围 4..=48）
    pub deadzone_px: u32,
    /// 是否绘制抗锯齿发光轨迹线与动作 HUD
    pub show_trail_hud: bool,
    /// 右键按住 + 滚轮扩展动作
    pub right_wheel_action: WheelGestureAction,
    /// 默认进程黑名单（不区分大小写）
    pub blacklist_processes: Vec<String>,
}

impl Default for GestureConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            deadzone_px: 8,
            show_trail_hud: true,
            right_wheel_action: WheelGestureAction::SwitchTabs,
            blacklist_processes: vec![
                String::from("mstsc.exe"),
                String::from("blender.exe"),
                String::from("acad.exe"),
            ],
        }
    }
}

/// 高精度鼠标连点器配置域
///
/// @description 遵循已确认产品决策：默认 F8 启停（ESC+F8 双急停）、10 ms 安全下限、迷你悬浮条仅运行期浮现
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClickerConfig {
    /// 连点器模块总开关
    pub enabled: bool,
    /// 启停热键（默认 F8 = 0x77）
    pub toggle_hotkey: HotkeySpec,
    /// 连点间隔（毫秒，默认 100 ms，安全下限 10 ms）
    pub interval_ms: u32,
    /// 随机抖动幅度（±ms，0 表示关闭抖动）
    pub jitter_ms: u32,
    /// 是否在运行期间自动浮现极简迷你状态条（停止即隐藏销毁）
    pub show_runtime_mini_bar: bool,
}

impl Default for ClickerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            toggle_hotkey: HotkeySpec::key_only(0x77),
            interval_ms: 100,
            jitter_ms: 0,
            show_runtime_mini_bar: true,
        }
    }
}

/// 日志与诊断配置域
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LogConfig {
    /// 当前生效日志级别（默认 INFO，支持设置页热切换）
    pub level: LogLevel,
    /// 单日志文件轮转上限（MB，默认 5 MB）
    pub max_file_size_mb: u32,
    /// 轮转保留历史文件份数（默认 5 份）
    pub max_rotations: u32,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            level: LogLevel::Info,
            max_file_size_mb: 5,
            max_rotations: 5,
        }
    }
}

/// Ergonkit 全局根配置模型
///
/// @description 单一 JSON 配置真源，带 schema_version 用于向前兼容迁移
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub schema_version: u32,
    pub general: GeneralConfig,
    pub screenshot: ScreenshotConfig,
    pub gesture: GestureConfig,
    pub clicker: ClickerConfig,
    pub logging: LogConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_SCHEMA_VERSION,
            general: GeneralConfig::default(),
            screenshot: ScreenshotConfig::default(),
            gesture: GestureConfig::default(),
            clicker: ClickerConfig::default(),
            logging: LogConfig::default(),
        }
    }
}

impl AppConfig {
    /// 对所有可配置数值执行安全边界钳位，防止外部手工篡改导致异常行为
    pub fn sanitize(&mut self) {
        self.schema_version = CURRENT_SCHEMA_VERSION;
        self.gesture.deadzone_px = self.gesture.deadzone_px.clamp(4, 48);
        self.clicker.interval_ms = self.clicker.interval_ms.clamp(CLICKER_SAFE_MIN_INTERVAL_MS, 60_000);
        let max_jitter = self.clicker.interval_ms / 2;
        self.clicker.jitter_ms = self.clicker.jitter_ms.min(max_jitter);
        self.logging.max_file_size_mb = self.logging.max_file_size_mb.clamp(1, 50);
        self.logging.max_rotations = self.logging.max_rotations.clamp(1, 20);
    }

    /// 序列化为带缩进的美观 JSON 文本
    pub fn to_pretty_json(&self) -> ErgonResult<String> {
        serde_json::to_string_pretty(self)
            .map_err(|e| ErgonError::Config(format!("序列化配置失败: {e}")))
    }
}

/// 配置迁移结果
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationOutcome {
    /// 迁移并校验后的有效配置
    pub config: AppConfig,
    /// 是否发生了版本迁移或数值修正（调用方据此决定是否立即回写磁盘）
    pub needs_save: bool,
    /// 原始读取到的 Schema 版本号
    pub original_schema_version: u32,
}

/// 配置无损迁移器
///
/// @description 解析任意历史版本 config.json，自动补齐新增字段、钳位非法参数并升级 schema_version
/// @author Ahxin
/// @date 2026-12-28
pub struct ConfigMigrator;

impl ConfigMigrator {
    /// 从原始 JSON 文本解析、迁移并校验配置
    pub fn parse_and_migrate(raw_json: &str) -> ErgonResult<MigrationOutcome> {
        let value: Value = serde_json::from_str(raw_json)
            .map_err(|e| ErgonError::Config(format!("JSON 语法无效: {e}")))?;

        let obj = value
            .as_object()
            .ok_or_else(|| ErgonError::Config(String::from("配置根节点必须是 JSON 对象")))?;

        let original_schema_version = obj
            .get("schema_version")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);

        if original_schema_version > CURRENT_SCHEMA_VERSION {
            return Err(ErgonError::Config(format!(
                "配置版本 v{original_schema_version} 高于当前程序支持的 v{CURRENT_SCHEMA_VERSION}"
            )));
        }

        let mut parsed: AppConfig = serde_json::from_value(value)
            .map_err(|e| ErgonError::Config(format!("配置字段反序列化失败: {e}")))?;

        let before_sanitize = parsed.clone();
        parsed.sanitize();
        let needs_save = original_schema_version != CURRENT_SCHEMA_VERSION || parsed != before_sanitize;

        Ok(MigrationOutcome {
            config: parsed,
            needs_save,
            original_schema_version,
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn default_config_roundtrip_is_clean() {
        let cfg = AppConfig::default();
        let json = cfg.to_pretty_json().unwrap();
        let outcome = ConfigMigrator::parse_and_migrate(&json).unwrap();
        assert_eq!(outcome.config, cfg);
        assert!(!outcome.needs_save);
        assert_eq!(outcome.original_schema_version, CURRENT_SCHEMA_VERSION);
    }

    #[test]
    fn legacy_v0_partial_config_migrates_and_clamps_unsafe_values() {
        let legacy = r#"{
            "gesture": { "deadzone_px": 1 },
            "clicker": { "interval_ms": 1, "jitter_ms": 99 }
        }"#;
        let outcome = ConfigMigrator::parse_and_migrate(legacy).unwrap();
        assert!(outcome.needs_save);
        assert_eq!(outcome.original_schema_version, 0);
        assert_eq!(outcome.config.schema_version, CURRENT_SCHEMA_VERSION);
        assert_eq!(outcome.config.gesture.deadzone_px, 4);
        assert_eq!(outcome.config.clicker.interval_ms, CLICKER_SAFE_MIN_INTERVAL_MS);
        assert_eq!(outcome.config.clicker.jitter_ms, CLICKER_SAFE_MIN_INTERVAL_MS / 2);
        assert_eq!(
            outcome.config.gesture.right_wheel_action,
            WheelGestureAction::SwitchTabs
        );
    }

    #[test]
    fn corrupted_json_returns_config_error() {
        let err = ConfigMigrator::parse_and_migrate("{ broken json").unwrap_err();
        assert!(matches!(err, ErgonError::Config(_)));
    }

    #[test]
    fn hotkey_label_formats_modifiers_and_key() {
        let hk = HotkeySpec {
            alt: true,
            ctrl: true,
            shift: false,
            win: false,
            vk: 0x41,
        };
        assert_eq!(hk.display_label(), "Ctrl+Alt+A");
        assert_eq!(HotkeySpec::key_only(0x70).display_label(), "F1");
        assert_eq!(HotkeySpec::key_only(0x77).display_label(), "F8");
    }
}
