//! Windows 系统语言探测与单语言按需加载器（PE RT_RCDATA + 可选外部目录覆盖）
//!
//! @description 启动与切换语言时严格仅加载目标 1 种语言资源：优先探测可选外部 `locales/<code>.lang`，
//!              否则通过 FindResourceW/LoadResource/LockResource 仅读取 PE `.rsrc` 节内对应 ID 的单个 RCDATA 资源；
//!              Windows 对未访问资源页保持惰性分页，未选中的其余 4 种语言永不读入工作集与堆内存
//! @author Ahxin
//! @date 2026-12-29

use std::fs;
use std::path::Path;
use std::slice;

use ergonkit_core::common::{AppLanguage, LocaleCatalog};
use windows::core::PCWSTR;
use windows::Win32::Globalization::GetUserDefaultLocaleName;
use windows::Win32::System::LibraryLoader::{
    FindResourceW, GetModuleHandleW, LoadResource, LockResource, SizeofResource,
};

/// Win32 标准资源类型常量 RT_RCDATA = MAKEINTRESOURCEW(10)
const RT_RCDATA_ID: usize = 10;

/// 语言资源加载来源标识（供日志观测与内存审计）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocaleSource {
    ExternalFile,
    PeResource,
    BuiltinFallback,
}

impl LocaleSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ExternalFile => "external_file",
            Self::PeResource => "pe_rcdata",
            Self::BuiltinFallback => "builtin_en_fallback",
        }
    }
}

/// 读取当前 Windows 用户界面默认语言并映射为 Ergonkit 支持的 5 种语言；无法获取或不在支持列表内回退 English
///
/// @description 调用 Win32 GetUserDefaultLocaleName 获取标准 BCP-47 区域标签（如 zh-CN / zh-TW / ja-JP / ko-KR / en-US）
/// @author Ahxin
/// @date 2026-12-29
pub fn detect_system_language() -> AppLanguage {
    // LOCALE_NAME_MAX_LENGTH = 85
    let mut buf = [0u16; 96];
    // SAFETY: buf 为有效栈上定长 UTF-16 缓冲区，GetUserDefaultLocaleName 写入以 NUL 结尾的 BCP-47 标签
    let len = unsafe { GetUserDefaultLocaleName(&mut buf) };
    if len <= 1 {
        return AppLanguage::English;
    }
    let slice_len = ((len as usize).saturating_sub(1)).min(buf.len());
    let tag = String::from_utf16_lossy(&buf[..slice_len]);
    AppLanguage::from_bcp47(&tag)
}

/// 按需加载单个指定语言的紧凑 Arena 资源包（严格不读取其他未选中语言）
///
/// @description 优先检查 `<data_dir>/locales/<code>.lang` 外部覆盖包，否则从 PE 内嵌独立 `RT_RCDATA` 节按 ID 单独加载
/// @author Ahxin
/// @date 2026-12-29
pub fn load_locale_on_demand(lang: AppLanguage, data_dir: &Path) -> (LocaleCatalog, LocaleSource) {
    // 1. 可选外部模块化语言包（仅打开当前选中的单个 .lang 文件）
    let external_path = data_dir
        .join("locales")
        .join(format!("{}.lang", lang.code()));
    if let Ok(raw) = fs::read_to_string(&external_path) {
        return (LocaleCatalog::parse(lang, &raw), LocaleSource::ExternalFile);
    }

    // 2. 从当前可执行文件 PE .rsrc 节中仅定位并读取该语言的独立 RCDATA 资源
    if let Some(raw) = read_embedded_locale_rcdata(lang.resource_id()) {
        return (LocaleCatalog::parse(lang, raw), LocaleSource::PeResource);
    }

    // 3. 极端兜底（例如单测进程未链接 .res 资源时）回退内置英文表
    (LocaleCatalog::builtin_english(), LocaleSource::BuiltinFallback)
}

fn read_embedded_locale_rcdata(resource_id: u16) -> Option<&'static str> {
    // SAFETY: 只读查询当前 EXE 镜像的独立 RT_RCDATA 资源；PE 资源内存生命周期与模块一致，无需手动释放
    unsafe {
        let module = GetModuleHandleW(None).ok()?;
        let res_name = PCWSTR(std::ptr::without_provenance::<u16>(usize::from(resource_id)));
        let res_type = PCWSTR(std::ptr::without_provenance::<u16>(RT_RCDATA_ID));
        let hrsrc = FindResourceW(Some(module), res_name, res_type);
        if hrsrc.is_invalid() || hrsrc.0.is_null() {
            return None;
        }
        let size = SizeofResource(Some(module), hrsrc) as usize;
        if size == 0 {
            return None;
        }
        let hglobal = LoadResource(Some(module), hrsrc).ok()?;
        let ptr = LockResource(hglobal);
        if ptr.is_null() {
            return None;
        }
        let bytes = slice::from_raw_parts(ptr.cast::<u8>(), size);
        std::str::from_utf8(bytes).ok()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use ergonkit_core::common::TextKey;

    #[test]
    fn system_language_detection_and_external_single_locale_load_work() {
        let detected = detect_system_language();
        assert!(AppLanguage::ALL.contains(&detected));

        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let assets_dir = manifest_dir
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("assets");
        let (ja_cat, source) = load_locale_on_demand(AppLanguage::Japanese, &assets_dir);
        assert_eq!(source, LocaleSource::ExternalFile);
        assert_eq!(ja_cat.language(), AppLanguage::Japanese);
        assert_eq!(ja_cat.get(TextKey::GeneralLanguage), "言語");
        assert!(ja_cat.heap_bytes() > 0 && ja_cat.heap_bytes() < 8192);
    }
}
