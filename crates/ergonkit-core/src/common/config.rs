//! 全局应用配置 Schema、校验与向前无损迁移
//!
//! @description 定义 config.json 的强类型配置模型与 ConfigMigrator，覆盖常规、截图贴图、鼠标手势、连点器与日志设置，确保老版本配置无损升级
//! @author Ahxin
//! @date 2026-12-28

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::error::{ErgonError, ErgonResult};
use super::i18n::{AppLanguage, TextKey};
use super::log_model::LogLevel;

/// 当前配置 Schema 最新版本号
pub const CURRENT_SCHEMA_VERSION: u32 = 2;

/// 连点器默认安全最小间隔（毫秒，100 CPS）
pub const CLICKER_SAFE_MIN_INTERVAL_MS: u32 = 10;

/// 应用外观主题模式（经典三态：跟随系统 / 浅色 / 深色）
///
/// @description 持久化保存用户偏好的深浅色主题，设置窗开启与系统主题变化时按此解析实际显示模式
/// @author Ahxin
/// @date 2026-12-29
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    /// 自动跟随 Windows 系统浅色/深色主题
    #[default]
    System,
    /// 始终浅色主题
    Light,
    /// 始终深色主题
    Dark,
}

impl ThemeMode {
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    /// 供设置界面展示的简洁中文标签
    pub const fn label(self) -> &'static str {
        match self {
            Self::System => "跟随系统",
            Self::Light => "浅色",
            Self::Dark => "深色",
        }
    }

    /// 结合系统当前深色状态解析实际应生效的深/浅色标志
    pub const fn resolve_is_dark(self, system_is_dark: bool) -> bool {
        match self {
            Self::System => system_is_dark,
            Self::Light => false,
            Self::Dark => true,
        }
    }
}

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

    /// 构造带自定义修饰键组合的快捷键描述
    pub const fn with_modifiers(
        ctrl: bool,
        alt: bool,
        shift: bool,
        win: bool,
        vk: u32,
    ) -> Self {
        Self {
            alt,
            ctrl,
            shift,
            win,
            vk,
        }
    }

    /// 判断虚拟键码是否为纯修饰键（Shift / Ctrl / Alt / Win），不可单独作为快捷键主键
    pub const fn is_modifier_vk(vk: u32) -> bool {
        matches!(vk, 0x10..=0x12 | 0x5B..=0x5C | 0xA0..=0xA5)
    }

    /// 判断虚拟键码是否为允许无 Ctrl/Alt/Win 单独绑定的功能键（F1–F24、PrtSc、Pause、ScrollLock）
    pub const fn is_function_or_special_single_key(vk: u32) -> bool {
        matches!(vk, 0x70..=0x87 | 0x2C | 0x13 | 0x91)
    }

    /// 校验该快捷键组合是否可安全绑定为全局热键（拦截 Esc、纯修饰键及易误触的普通单字母/数字输入键）
    pub fn validate_binding(self) -> Result<(), TextKey> {
        if self.vk == 0 || Self::is_modifier_vk(self.vk) {
            return Err(TextKey::HotkeyErrNeedKey);
        }
        if self.vk == 0x1B {
            return Err(TextKey::HotkeyErrNoEsc);
        }
        if !self.ctrl && !self.alt && !self.win {
            if Self::is_function_or_special_single_key(self.vk) {
                return Ok(());
            }
            if self.shift {
                return Err(TextKey::HotkeyErrShiftOnly);
            }
            return Err(TextKey::HotkeyErrNeedMod);
        }
        Ok(())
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

/// 将常见 Win32 虚拟键码转换为人类可读显示文本
pub fn vk_display_name(vk: u32) -> String {
    match vk {
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        0x30..=0x39 => format!("{}", (vk as u8) as char),
        0x41..=0x5A => format!("{}", (vk as u8) as char),
        0x60..=0x69 => format!("Num{}", vk - 0x60),
        0x6A => String::from("Num*"),
        0x6B => String::from("Num+"),
        0x6D => String::from("Num-"),
        0x6E => String::from("Num."),
        0x6F => String::from("Num/"),
        0x08 => String::from("Backspace"),
        0x09 => String::from("Tab"),
        0x0D => String::from("Enter"),
        0x13 => String::from("Pause"),
        0x1B => String::from("Esc"),
        0x20 => String::from("Space"),
        0x21 => String::from("PgUp"),
        0x22 => String::from("PgDn"),
        0x23 => String::from("End"),
        0x24 => String::from("Home"),
        0x25 => String::from("Left"),
        0x26 => String::from("Up"),
        0x27 => String::from("Right"),
        0x28 => String::from("Down"),
        0x2C => String::from("PrtSc"),
        0x2D => String::from("Ins"),
        0x2E => String::from("Del"),
        0x91 => String::from("ScrLk"),
        0xBA => String::from(";"),
        0xBB => String::from("="),
        0xBC => String::from(","),
        0xBD => String::from("-"),
        0xBE => String::from("."),
        0xBF => String::from("/"),
        0xC0 => String::from("`"),
        0xDB => String::from("["),
        0xDC => String::from("\\"),
        0xDD => String::from("]"),
        0xDE => String::from("'"),
        other => format!("VK(0x{other:02X})"),
    }
}

/// 应用内可配置全局热键槽位标识（用于应用内热键冲突校验）
///
/// @description 统一索引截图、快速截图、桌面贴图与连点器全部热键配置项
/// @author Ahxin
/// @date 2026-12-29
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HotkeySlot {
    ScreenshotCapture,
    ScreenshotQuickCapture,
    ScreenshotPin,
    ClickerToggle,
}

impl HotkeySlot {
    pub const ALL: [Self; 4] = [
        Self::ScreenshotCapture,
        Self::ScreenshotQuickCapture,
        Self::ScreenshotPin,
        Self::ClickerToggle,
    ];

    pub const fn text_key(self) -> TextKey {
        match self {
            Self::ScreenshotCapture => TextKey::HotkeyCapture,
            Self::ScreenshotQuickCapture => TextKey::HotkeyQuickCapture,
            Self::ScreenshotPin => TextKey::HotkeyPin,
            Self::ClickerToggle => TextKey::HotkeyClickerToggle,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::ScreenshotCapture => "普通截图",
            Self::ScreenshotQuickCapture => "快速截图",
            Self::ScreenshotPin => "桌面贴图",
            Self::ClickerToggle => "连点器启停",
        }
    }
}

/// 常规设置域
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    /// 开机自启模式（默认禁用，启用时默认标准用户权限）
    pub autostart: AutostartMode,
    /// 外观主题模式（默认跟随系统，可切换浅色/深色）
    pub theme: ThemeMode,
    /// 用户显式选择的界面语言；None 表示默认自动与操作系统语言保持一致（无法识别回退 English）
    pub language: Option<AppLanguage>,
    /// 是否全局暂停（开启后挂起全部全局热键、截图贴图及未来手势/连点功能）
    pub global_paused: bool,
    /// 是否优先使用便携目录保存配置与日志
    pub prefer_portable: bool,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            autostart: AutostartMode::Disabled,
            theme: ThemeMode::System,
            language: None,
            global_paused: false,
            prefer_portable: true,
        }
    }
}

/// 截图与桌面贴图配置域
///
/// @description 支持普通截图、快速截图（松手即复制）与桌面贴图三项独立可自定义全局热键，以及窗口与 UI 控件智能吸附开关
/// @author Ahxin
/// @date 2026-12-29
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScreenshotConfig {
    /// 截图模块总开关
    pub enabled: bool,
    /// 普通截图触发热键（默认 F1 = 0x70）
    pub capture_hotkey: HotkeySpec,
    /// 快速截图触发热键（选定区域后直接复制退出，默认 Shift+F1）
    pub quick_capture_hotkey: HotkeySpec,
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
            quick_capture_hotkey: HotkeySpec::with_modifiers(false, false, true, false, 0x70),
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

    /// 读取指定槽位当前配置的快捷键
    pub fn hotkey_for(&self, slot: HotkeySlot) -> HotkeySpec {
        match slot {
            HotkeySlot::ScreenshotCapture => self.screenshot.capture_hotkey,
            HotkeySlot::ScreenshotQuickCapture => self.screenshot.quick_capture_hotkey,
            HotkeySlot::ScreenshotPin => self.screenshot.pin_hotkey,
            HotkeySlot::ClickerToggle => self.clicker.toggle_hotkey,
        }
    }

    /// 更新指定槽位的快捷键配置
    pub fn set_hotkey(&mut self, slot: HotkeySlot, spec: HotkeySpec) {
        match slot {
            HotkeySlot::ScreenshotCapture => self.screenshot.capture_hotkey = spec,
            HotkeySlot::ScreenshotQuickCapture => self.screenshot.quick_capture_hotkey = spec,
            HotkeySlot::ScreenshotPin => self.screenshot.pin_hotkey = spec,
            HotkeySlot::ClickerToggle => self.clicker.toggle_hotkey = spec,
        }
    }

    /// 检查候选快捷键是否与本应用其他热键槽位冲突
    pub fn find_hotkey_conflict(
        &self,
        target: HotkeySlot,
        candidate: HotkeySpec,
    ) -> Option<HotkeySlot> {
        HotkeySlot::ALL
            .into_iter()
            .find(|&slot| slot != target && self.hotkey_for(slot) == candidate)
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
        assert_eq!(
            HotkeySpec::with_modifiers(false, false, true, false, 0x70).display_label(),
            "Shift+F1"
        );
        assert_eq!(HotkeySpec::key_only(0x7C).display_label(), "F13");
        assert_eq!(HotkeySpec::key_only(0x65).display_label(), "Num5");
    }

    #[test]
    fn v1_config_migrates_losslessly_to_v2_with_default_quick_capture_hotkey() {
        let v1 = r#"{
            "schema_version": 1,
            "screenshot": {
                "enabled": true,
                "capture_hotkey": { "alt": true, "ctrl": false, "shift": false, "win": false, "vk": 65 },
                "pin_hotkey": { "alt": false, "ctrl": false, "shift": false, "win": false, "vk": 114 },
                "smart_window_snap": false
            }
        }"#;
        let outcome = ConfigMigrator::parse_and_migrate(v1).unwrap();
        assert!(outcome.needs_save);
        assert_eq!(outcome.original_schema_version, 1);
        assert_eq!(outcome.config.schema_version, CURRENT_SCHEMA_VERSION);
        assert_eq!(
            outcome.config.screenshot.capture_hotkey.display_label(),
            "Alt+A"
        );
        assert_eq!(
            outcome.config.screenshot.quick_capture_hotkey.display_label(),
            "Shift+F1"
        );
        assert!(!outcome.config.screenshot.smart_window_snap);
    }

    #[test]
    fn hotkey_validation_and_internal_conflict_detection_work() {
        assert!(HotkeySpec::key_only(0x70).validate_binding().is_ok()); // F1
        assert!(HotkeySpec::with_modifiers(false, false, true, false, 0x70)
            .validate_binding()
            .is_ok()); // Shift+F1
        assert!(HotkeySpec::with_modifiers(true, true, false, false, 0x41)
            .validate_binding()
            .is_ok()); // Ctrl+Alt+A

        assert!(HotkeySpec::key_only(0x41).validate_binding().is_err()); // 单按 A 禁止
        assert!(HotkeySpec::with_modifiers(false, false, true, false, 0x41)
            .validate_binding()
            .is_err()); // 仅 Shift+A 禁止
        assert!(HotkeySpec::key_only(0x1B).validate_binding().is_err()); // Esc 保留取消
        assert!(HotkeySpec::key_only(0x11).validate_binding().is_err()); // 纯 Ctrl 禁止

        let cfg = AppConfig::default();
        assert_eq!(
            cfg.find_hotkey_conflict(
                HotkeySlot::ScreenshotQuickCapture,
                cfg.screenshot.capture_hotkey
            ),
            Some(HotkeySlot::ScreenshotCapture)
        );
        assert_eq!(
            cfg.find_hotkey_conflict(
                HotkeySlot::ScreenshotQuickCapture,
                cfg.screenshot.quick_capture_hotkey
            ),
            None
        );
    }

    #[test]
    fn theme_mode_resolves_and_backward_compat_defaults_to_system() {
        assert!(ThemeMode::System.resolve_is_dark(true));
        assert!(!ThemeMode::System.resolve_is_dark(false));
        assert!(!ThemeMode::Light.resolve_is_dark(true));
        assert!(ThemeMode::Dark.resolve_is_dark(false));

        // 缺少 theme 字段的旧版 v2 配置自动默认跟随系统
        let v2_without_theme = r#"{
            "schema_version": 2,
            "general": { "autostart": "disabled", "global_paused": false }
        }"#;
        let outcome = ConfigMigrator::parse_and_migrate(v2_without_theme).unwrap();
        assert_eq!(outcome.config.general.theme, ThemeMode::System);
        assert!(!outcome.needs_save);

        let mut cfg = AppConfig::default();
        cfg.general.theme = ThemeMode::Dark;
        cfg.general.language = Some(AppLanguage::Japanese);
        let json = cfg.to_pretty_json().unwrap();
        let reparsed = ConfigMigrator::parse_and_migrate(&json).unwrap();
        assert_eq!(reparsed.config.general.theme, ThemeMode::Dark);
        assert_eq!(reparsed.config.general.language, Some(AppLanguage::Japanese));
    }
}
