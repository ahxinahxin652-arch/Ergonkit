//! 轻量按需多语言引擎（单语言紧凑平铺内存池，零 HashMap / 零全量常驻）
//!
//! @description 定义支持语言枚举、BCP-47 系统语言匹配、全量 UI 文案键与单一连续 Arena 结构的 LocaleCatalog；
//!              同一时刻仅将当前选中的 1 种语言加载至内存（~3 KB），切换语言即刻释放旧语言内存
//! @author Ahxin
//! @date 2026-12-29

use serde::{Deserialize, Serialize};

/// 支持的应用界面语言（严格覆盖 5 种常用语言）
///
/// @description 配置文件中以标准 BCP-47 短码持久化；未指定时启动按系统语言自动匹配，无法识别回退 English
/// @author Ahxin
/// @date 2026-12-29
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AppLanguage {
    #[serde(rename = "en")]
    English,
    #[serde(rename = "zh-CN")]
    ZhCn,
    #[serde(rename = "zh-TW")]
    ZhTw,
    #[serde(rename = "ja")]
    Japanese,
    #[serde(rename = "ko")]
    Korean,
}

impl AppLanguage {
    /// 全部可选语言顺序（下拉列表展示顺序）
    pub const ALL: [Self; 5] = [
        Self::English,
        Self::ZhCn,
        Self::ZhTw,
        Self::Japanese,
        Self::Korean,
    ];

    /// 标准短码（对应 assets/locales/<code>.lang 与 config.json 序列化值）
    pub const fn code(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::ZhCn => "zh-CN",
            Self::ZhTw => "zh-TW",
            Self::Japanese => "ja",
            Self::Korean => "ko",
        }
    }

    /// 语言原生自称（避免误切至陌生语言后无法辨认切回）
    pub const fn native_label(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::ZhCn => "简体中文",
            Self::ZhTw => "繁體中文",
            Self::Japanese => "日本語",
            Self::Korean => "한국어",
        }
    }

    /// 对应 DirectWrite 字体排版区域标签（保障简/繁/日/韩字形各自精准呈现）
    pub const fn dwrite_locale(self) -> &'static str {
        match self {
            Self::English => "en-US",
            Self::ZhCn => "zh-CN",
            Self::ZhTw => "zh-TW",
            Self::Japanese => "ja-JP",
            Self::Korean => "ko-KR",
        }
    }

    /// 对应 PE `.rsrc` 节内独立 `RT_RCDATA` 资源 ID（OS 按需惰性分页，未选语言永不读入工作集）
    pub const fn resource_id(self) -> u16 {
        match self {
            Self::English => 201,
            Self::ZhCn => 202,
            Self::ZhTw => 203,
            Self::Japanese => 204,
            Self::Korean => 205,
        }
    }

    /// 从 Windows 返回的 BCP-47 系统语言标签解析对应支持语言；无法识别或空串一律回退 English
    pub fn from_bcp47(tag: &str) -> Self {
        let lower = tag.trim().to_ascii_lowercase();
        if lower.is_empty() {
            return Self::English;
        }
        if lower == "zh" || lower.starts_with("zh-") || lower.starts_with("zh_") {
            if lower.contains("hant")
                || lower.contains("-tw")
                || lower.contains("_tw")
                || lower.contains("-hk")
                || lower.contains("_hk")
                || lower.contains("-mo")
                || lower.contains("_mo")
            {
                return Self::ZhTw;
            }
            return Self::ZhCn;
        }
        if lower == "ja" || lower.starts_with("ja-") || lower.starts_with("ja_") {
            return Self::Japanese;
        }
        if lower == "ko" || lower.starts_with("ko-") || lower.starts_with("ko_") {
            return Self::Korean;
        }
        Self::English
    }
}

macro_rules! define_text_keys {
    ($($variant:ident => ($key:literal, $en:literal)),* $(,)?) => {
        /// 全量界面文案强类型索引键（编译期零拼写错误，运行时 O(1) 扁平数组直查）
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[repr(u16)]
        pub enum TextKey {
            $($variant,)*
        }

        impl TextKey {
            pub const ALL: &'static [Self] = &[$(Self::$variant,)*];
            pub const COUNT: usize = Self::ALL.len();

            /// 对应 `.lang` 文件中的键名
            pub const fn as_key(self) -> &'static str {
                match self {
                    $(Self::$variant => $key,)*
                }
            }

            /// 按 `.lang` 文件键名反查强类型枚举
            pub fn from_key(raw: &str) -> Option<Self> {
                match raw {
                    $($key => Some(Self::$variant),)*
                    _ => None,
                }
            }

            /// 极端缺失或纯单测环境下的兜底英文文本（非英文译文零编入代码段）
            pub const fn fallback_en(self) -> &'static str {
                match self {
                    $(Self::$variant => $en,)*
                }
            }
        }
    };
}

define_text_keys! {
    // 设置窗标题与左侧导航
    SettingsWindowTitle => ("settings.window_title", "Ergonkit Settings"),
    TabGeneral => ("tab.general", "General"),
    TabScreenshot => ("tab.screenshot", "Capture & Pin"),
    TabGesture => ("tab.gesture", "Gestures"),
    TabClicker => ("tab.clicker", "Auto Clicker"),
    TabDiagnostics => ("tab.diagnostics", "Diagnostics"),

    // 常规设置页
    GeneralGlobalPause => ("general.global_pause", "Global Pause"),
    GeneralLanguage => ("general.language", "Language"),
    GeneralTheme => ("general.theme", "Theme"),
    GeneralAutostart => ("general.autostart", "Autostart"),
    GeneralDataDir => ("general.data_dir", "Data Folder"),
    GeneralOpenDir => ("general.open_dir", "Open"),
    GeneralAboutPrefix => ("general.about_prefix", "About Ergonkit"),
    ThemeSystem => ("theme.system", "System"),
    ThemeLight => ("theme.light", "Light"),
    ThemeDark => ("theme.dark", "Dark"),
    AutostartDisabled => ("autostart.disabled", "Off"),
    AutostartStandard => ("autostart.standard", "Standard"),
    AutostartElevated => ("autostart.elevated", "Admin"),

    // 截图与贴图设置页
    ScreenshotEnable => ("screenshot.enable", "Enable Capture & Pin"),
    ScreenshotSmartSnap => ("screenshot.smart_snap", "Window Snap"),
    HotkeyCapture => ("hotkey.capture", "Screenshot"),
    HotkeyQuickCapture => ("hotkey.quick_capture", "Quick Capture"),
    HotkeyPin => ("hotkey.pin", "Pin to Screen"),
    HotkeyClickerToggle => ("hotkey.clicker_toggle", "Auto Clicker"),
    HotkeyRecordingPlaceholder => ("hotkey.recording_placeholder", "Press keys..."),
    HotkeyPromptPress => ("hotkey.prompt_press", "Press new key for {0} (Esc to cancel)"),
    HotkeyCancelled => ("hotkey.cancelled", "Hotkey recording cancelled"),
    HotkeyFocusLost => ("hotkey.focus_lost", "Hotkey recording cancelled"),
    HotkeySaved => ("hotkey.saved", "Saved {0}: {1}"),
    HotkeyConflict => ("hotkey.conflict", "{0} conflicts with {1}"),
    HotkeyOsOccupied => ("hotkey.os_occupied", "{0} is in use by another app"),
    HotkeyErrNeedKey => ("hotkey.err_need_key", "Press a valid main key"),
    HotkeyErrNoEsc => ("hotkey.err_no_esc", "Esc is reserved for cancel"),
    HotkeyErrShiftOnly => ("hotkey.err_shift_only", "Use Ctrl/Alt/Win or F1-F24"),
    HotkeyErrNeedMod => ("hotkey.err_need_mod", "Combine with Ctrl/Alt/Win or use F1-F24"),

    // 诊断与日志页
    DiagPrivateWs => ("diag.private_ws", "Private Memory"),
    DiagTotalWs => ("diag.total_ws", "Total WS {0} MB"),
    DiagPrivateCommit => ("diag.private_commit", "Private Commit"),
    DiagHookP99 => ("diag.hook_p99", "Hook P99"),
    DiagHookStandby => ("diag.hook_standby", "Standby"),
    DiagHookSamples => ("diag.hook_samples", "N={0} · Slow {1}"),
    DiagHandlesGui => ("diag.handles_gui", "GDI / USER"),
    DiagHandlesKernel => ("diag.handles_kernel", "Handles {0}"),
    DiagPermAdmin => ("diag.perm_admin", "Admin (High IL)"),
    DiagPermStandard => ("diag.perm_standard", "Standard (Medium IL)"),
    DiagLogLevel => ("diag.log_level", "Log Level"),
    DiagLogsCard => ("diag.logs_card", "Logs"),
    DiagExportSnapshot => ("diag.export_snapshot", "Export"),
    DiagLogsDir => ("diag.logs_dir", "Logs Dir"),
    DiagLogLevelChanged => ("diag.log_level_changed", "Log level: {0}"),
    DiagExportOk => ("diag.export_ok", "Saved: {0}"),
    DiagExportErr => ("diag.export_err", "Export failed: {0}"),
    ErrOpenDir => ("err.open_dir", "Failed to open folder: {0}"),
    ErrOpenUrl => ("err.open_url", "Failed to open link: {0}"),

    // 系统托盘提示与右键菜单
    TrayTipRunning => ("tray.tip_running", "Ergonkit - Productivity Toolkit"),
    TrayTipPaused => ("tray.tip_paused", "Ergonkit (Paused)"),
    TrayGlobalPause => ("tray.global_pause", "Global Pause"),
    TrayGlobalPauseActive => ("tray.global_pause_active", "Global Pause (Active)"),
    TrayScreenshot => ("tray.screenshot", "Screenshot ({0})"),
    TrayQuickScreenshot => ("tray.quick_screenshot", "Quick Capture ({0})"),
    TrayPinClipboard => ("tray.pin_clipboard", "Pin Clipboard ({0})"),
    TrayRestorePins => ("tray.restore_pins", "Restore Closed Pins ({0})"),
    TrayDestroyAllPins => ("tray.destroy_all_pins", "Destroy All Pins ({0})"),
    TrayOpenSettings => ("tray.open_settings", "Settings..."),
    TrayExportDiagnostics => ("tray.export_diagnostics", "Export Diagnostics"),
    TrayOpenLogs => ("tray.open_logs", "Open Logs Folder"),
    TrayExit => ("tray.exit", "Exit Ergonkit"),

    // 贴图四分区右键菜单
    PinCopy => ("pin.copy", "Copy (Ctrl+C)"),
    PinSaveAs => ("pin.save_as", "Save As... (Ctrl+S)"),
    PinToolbar => ("pin.toolbar", "Toolbar"),
    PinBorder => ("pin.border", "Border"),
    PinZoom => ("pin.zoom", "Zoom"),
    PinCurrentZoom => ("pin.current_zoom", "Current: {0}%"),
    PinOpacity => ("pin.opacity", "Opacity"),
    PinCurrentOpacity => ("pin.current_opacity", "Current: {0}%"),
    PinReset => ("pin.reset", "Reset"),
    PinClose => ("pin.close", "Close"),
    PinDestroy => ("pin.destroy", "Destroy"),
    PinInfoOrig => ("pin.info_orig", "Original: {0} x {1} px"),
    PinInfoDisplay => ("pin.info_display", "Display: {0} x {1} px ({2}%)"),
    PinInfoPos => ("pin.info_pos", "Position: ({0}, {1})"),
    PinInfoOpacity => ("pin.info_opacity", "Opacity: {0}%"),
    PinInfoBorder => ("pin.info_border", "Border: {0}"),
    PinInfoOn => ("pin.info_on", "On"),
    PinInfoOff => ("pin.info_off", "Off"),
    PinInfoAnnotations => ("pin.info_annotations", "Annotations: {0}"),
    PinInfoFormat => ("pin.info_format", "Format: 32-bit BGRA"),
    PinInfoMem => ("pin.info_mem", "Image RAM: {0} MB"),

    // 截图/贴图共享图标工具栏悬浮提示与遮罩提示
    ToolRect => ("tool.rect", "Rectangle"),
    ToolEllipse => ("tool.ellipse", "Ellipse"),
    ToolArrow => ("tool.arrow", "Arrow"),
    ToolFreehand => ("tool.freehand", "Brush"),
    ToolMosaic => ("tool.mosaic", "Mosaic"),
    ToolStepBadge => ("tool.step_badge", "Number"),
    ToolText => ("tool.text", "Text"),
    ToolUndo => ("tool.undo", "Undo (Ctrl+Z)"),
    ToolRedo => ("tool.redo", "Redo (Ctrl+Y)"),
    ToolPin => ("tool.pin", "Pin to Screen"),
    ToolCopy => ("tool.copy", "Copy (Ctrl+C)"),
    ToolSave => ("tool.save", "Save (Ctrl+S)"),
    ToolCancel => ("tool.cancel", "Cancel (Esc)"),
    ToolFinish => ("tool.finish", "Copy & Done (Enter)"),
    ToolFinishPin => ("tool.finish_pin", "Done"),
    OverlayTipQuick => ("overlay.tip_quick", "Quick: release to copy"),
    OverlayTipNormal => ("overlay.tip_normal", "C copy · Shift HEX/RGB"),
    OverlayHintLocked => (
        "overlay.hint_locked",
        "Double-click to copy · {0} to pin · Right-click to reselect"
    ),
    OverlayCopiedHex => ("overlay.copied_hex", "Copied {0}"),

    // 分组持久化与 Plan B 画册窗文案
    GroupDefaultName => ("group.default_name", "Default"),
    GroupPresetName => ("group.preset_name", "Group {0}"),
    GroupNotSaved => ("group.not_saved", "Memory"),
    GroupSectionTitle => ("group.section_title", "Pin Groups"),
    GroupAddButton => ("group.add_button", "+ New"),
    GroupNamePlaceholder => ("group.name_placeholder", "Group name..."),
    GroupActionOpenDir => ("group.action_open_dir", "Open group folder"),
    GroupActionRename => ("group.action_rename", "Rename group"),
    GroupActionClear => ("group.action_clear", "Clear images"),
    GroupActionDelete => ("group.action_delete", "Delete group"),
    GroupSwitched => ("group.switched", "Active group: {0}"),
    GroupCreated => ("group.created", "Added group: {0}"),
    GroupRenamed => ("group.renamed", "Renamed: {0}"),
    GroupCleared => ("group.cleared", "Cleared {0} ({1})"),
    GroupDeleted => ("group.deleted", "Deleted group: {0}"),
    GroupErrLimit => ("group.err_limit", "Up to {0} groups allowed"),
    GroupErrEmptyName => ("group.err_empty_name", "Group name cannot be empty"),
    TrayGroupMenu => ("tray.group_menu", "Group: {0}"),
    TrayGroupDefaultItem => ("tray.group_default_item", "{0} (No Save)"),
    TrayGroupOpenDir => ("tray.group_open_dir", "Open Group Folder"),
    TrayGroupClear => ("tray.group_clear", "Clear Group ({0})"),
    TrayPinGallery => ("tray.pin_gallery", "Pin / Next ({0})"),
    PinGalleryPrev => ("pin.gallery_prev", "Previous (PageUp)"),
    PinGalleryNext => ("pin.gallery_next", "Next (PageDown)"),
    PinGalleryDetach => ("pin.gallery_detach", "Pin Copy"),
    PinMoveToGroup => ("pin.move_to_group", "Group: {0}"),
    PinDeleteFromGroup => ("pin.delete_from_group", "Delete from Group"),
    PinInfoDiskBacking => ("pin.info_disk_backing", "Storage: Disk PNG (0 MB RAM)"),
    OverlayGroupSaving => ("overlay.group_saving", "Save: {0} ({1}) · Tab"),
}

/// 单语言紧凑平铺内存池（整份语言包仅占 1 次连续堆分配，零 HashMap 开销）
///
/// @description 每次仅装载 1 种语言；切换语言时直接整体替换并释放旧 Arena 内存
/// @author Ahxin
/// @date 2026-12-29
#[derive(Debug, Clone)]
pub struct LocaleCatalog {
    language: AppLanguage,
    arena: String,
    spans: [(u32, u32); TextKey::COUNT],
}

impl LocaleCatalog {
    /// 构造零堆分配的英文兜底语言表（仅在资源文件不可用或纯单测时使用）
    pub fn builtin_english() -> Self {
        Self {
            language: AppLanguage::English,
            arena: String::new(),
            spans: [(0, 0); TextKey::COUNT],
        }
    }

    /// 解析单个 `.lang` 文本资源为紧凑平铺 Arena（忽略注释行、空行与 UTF-8 BOM）
    pub fn parse(language: AppLanguage, raw: &str) -> Self {
        let content = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
        let mut arena = String::with_capacity(content.len());
        let mut spans = [(0u32, 0u32); TextKey::COUNT];

        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((raw_k, raw_v)) = trimmed.split_once('=') else {
                continue;
            };
            let key_str = raw_k.trim();
            let Some(key) = TextKey::from_key(key_str) else {
                continue;
            };
            let val = raw_v.trim();
            let start = arena.len() as u32;
            arena.push_str(val);
            let len = val.len() as u32;
            spans[key as usize] = (start, len);
        }

        arena.shrink_to_fit();
        Self {
            language,
            arena,
            spans,
        }
    }

    /// 当前常驻内存的语言枚举
    pub const fn language(&self) -> AppLanguage {
        self.language
    }

    /// O(1) 零分配查询文案；缺失时回退英文默认文案
    pub fn get(&self, key: TextKey) -> &str {
        let (start, len) = self.spans[key as usize];
        if len == 0 {
            return key.fallback_en();
        }
        let s = start as usize;
        let e = s.saturating_add(len as usize);
        self.arena.get(s..e).unwrap_or_else(|| key.fallback_en())
    }

    /// 替换单个 `{0}` 占位符的轻量模板格式化
    pub fn fmt1(&self, key: TextKey, a0: &str) -> String {
        self.get(key).replace("{0}", a0)
    }

    /// 替换 `{0}` / `{1}` 占位符的轻量模板格式化
    pub fn fmt2(&self, key: TextKey, a0: &str, a1: &str) -> String {
        self.get(key).replace("{0}", a0).replace("{1}", a1)
    }

    /// 替换 `{0}` / `{1}` / `{2}` 占位符的轻量模板格式化
    pub fn fmt3(&self, key: TextKey, a0: &str, a1: &str, a2: &str) -> String {
        self.get(key)
            .replace("{0}", a0)
            .replace("{1}", a1)
            .replace("{2}", a2)
    }

    /// 返回当前单语言 Arena 占用的精确堆字节数（供内存审计与日志记录）
    pub fn heap_bytes(&self) -> usize {
        self.arena.capacity()
    }

    /// 返回当前成功解析的键数量（供测试校验语言包完整性）
    pub fn populated_count(&self) -> usize {
        self.spans.iter().filter(|&&(_, len)| len > 0).count()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn bcp47_maps_supported_languages_and_falls_back_to_english() {
        assert_eq!(AppLanguage::from_bcp47("zh-CN"), AppLanguage::ZhCn);
        assert_eq!(AppLanguage::from_bcp47("zh-Hans-SG"), AppLanguage::ZhCn);
        assert_eq!(AppLanguage::from_bcp47("zh-TW"), AppLanguage::ZhTw);
        assert_eq!(AppLanguage::from_bcp47("zh-HK"), AppLanguage::ZhTw);
        assert_eq!(AppLanguage::from_bcp47("zh-Hant"), AppLanguage::ZhTw);
        assert_eq!(AppLanguage::from_bcp47("ja-JP"), AppLanguage::Japanese);
        assert_eq!(AppLanguage::from_bcp47("ko-KR"), AppLanguage::Korean);
        assert_eq!(AppLanguage::from_bcp47("en-US"), AppLanguage::English);
        assert_eq!(AppLanguage::from_bcp47("fr-FR"), AppLanguage::English);
        assert_eq!(AppLanguage::from_bcp47(""), AppLanguage::English);
    }

    #[test]
    fn catalog_parses_single_arena_and_falls_back_on_missing_key() {
        let raw = "\u{FEFF}# sample\ntab.general = 常规\ntray.screenshot = 截图 ({0})\n";
        let cat = LocaleCatalog::parse(AppLanguage::ZhCn, raw);
        assert_eq!(cat.language(), AppLanguage::ZhCn);
        assert_eq!(cat.get(TextKey::TabGeneral), "常规");
        assert_eq!(cat.fmt1(TextKey::TrayScreenshot, "F1"), "截图 (F1)");
        // 未提供键时安全回退内置英文
        assert_eq!(cat.get(TextKey::TabDiagnostics), "Diagnostics");
        assert!(cat.heap_bytes() < 64);
    }

    #[test]
    fn all_five_locale_files_exist_and_cover_every_text_key() {
        let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let locales_dir = manifest_dir
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("assets")
            .join("locales");

        for lang in AppLanguage::ALL {
            let path = locales_dir.join(format!("{}.lang", lang.code()));
            let raw = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("读取语言包失败 {}: {e}", path.display()));
            let catalog = LocaleCatalog::parse(lang, &raw);
            let mut missing = Vec::new();
            for &key in TextKey::ALL {
                let (_, len) = catalog.spans[key as usize];
                if len == 0 {
                    missing.push(key.as_key());
                }
            }
            assert!(
                missing.is_empty(),
                "语言包 {} 缺少以下键: {:?}",
                lang.code(),
                missing
            );
            assert_eq!(catalog.populated_count(), TextKey::COUNT);
        }
    }
}
