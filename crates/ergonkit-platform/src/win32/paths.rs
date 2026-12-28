//! 数据目录解析、原子落盘与损坏配置自愈
//!
//! @description 兼容开发目录、绿色便携目录与 %LOCALAPPDATA%\Ergonkit；采用 tmp + Flush + MoveFileExW 原子写盘，损坏配置自动备份回退
//! @author Ahxin
//! @date 2026-12-28

use std::env;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use ergonkit_core::common::{
    AppConfig, Clock, ConfigMigrator, ErgonError, ErgonResult, LogDomain, LogLevel,
};
use windows::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use super::raii::{as_pcwstr, to_wide_null};
use crate::diagnostics::AsyncLogger;

/// 运行期核心目录与配置路径集合
///
/// @description 统一管理数据根目录、配置文件路径、日志目录路径与便携运行模式标志
/// @author Ahxin
/// @date 2026-12-28
#[derive(Debug, Clone)]
pub struct AppPaths {
    pub data_dir: PathBuf,
    pub config_path: PathBuf,
    pub logs_dir: PathBuf,
    pub is_portable: bool,
}

impl AppPaths {
    /// 自动探测运行环境（开发仓库 / 绿色便携 / 标准安装）并确保目录就绪
    pub fn resolve_and_prepare() -> ErgonResult<Self> {
        let exe_path = env::current_exe()
            .map_err(|e| ErgonError::Io(format!("无法获取当前可执行文件路径: {e}")))?;
        let exe_dir = exe_path
            .parent()
            .ok_or_else(|| ErgonError::Io(String::from("无法定位程序所在目录")))?
            .to_path_buf();

        // 1. 开发期目录识别（target/debug 或 target/release 下且仓库根目录存在 Cargo.toml + .logs）
        if let Some(repo_root) = detect_dev_repo_root(&exe_dir) {
            let paths = Self {
                data_dir: repo_root.clone(),
                config_path: repo_root.join("config.local.json"),
                logs_dir: repo_root.join(".logs"),
                is_portable: true,
            };
            paths.ensure_dirs()?;
            return Ok(paths);
        }

        // 2. 绿色便携模式识别（程序同目录存在 .portable 或已有 config.json）
        let portable_marker = exe_dir.join(".portable");
        let sibling_config = exe_dir.join("config.json");
        if portable_marker.exists() || sibling_config.exists() {
            let paths = Self {
                data_dir: exe_dir.clone(),
                config_path: sibling_config,
                logs_dir: exe_dir.join(".logs"),
                is_portable: true,
            };
            paths.ensure_dirs()?;
            return Ok(paths);
        }

        // 3. 标准安装目录（%LOCALAPPDATA%\Ergonkit\），若环境变量缺失则回退程序同级目录
        let base_dir = env::var_os("LOCALAPPDATA")
            .map(|v| PathBuf::from(v).join("Ergonkit"))
            .unwrap_or_else(|| exe_dir.clone());
        let paths = Self {
            data_dir: base_dir.clone(),
            config_path: base_dir.join("config.json"),
            logs_dir: base_dir.join(".logs"),
            is_portable: false,
        };
        paths.ensure_dirs()?;
        Ok(paths)
    }

    fn ensure_dirs(&self) -> ErgonResult<()> {
        fs::create_dir_all(&self.data_dir)
            .map_err(|e| ErgonError::Io(format!("创建数据目录失败: {e}")))?;
        fs::create_dir_all(&self.logs_dir)
            .map_err(|e| ErgonError::Io(format!("创建日志目录失败: {e}")))?;
        Ok(())
    }
}

fn detect_dev_repo_root(exe_dir: &Path) -> Option<PathBuf> {
    let parent = exe_dir.parent()?;
    if parent.file_name()?.to_string_lossy().eq_ignore_ascii_case("target") {
        let repo_root = parent.parent()?;
        if repo_root.join("Cargo.toml").is_file() && repo_root.join(".logs").is_dir() {
            return Some(repo_root.to_path_buf());
        }
    }
    None
}

/// 原子写入 UTF-8 文本文件（写入 .tmp → Flush → MoveFileExW 原子替换）
pub fn atomic_write_utf8(path: &Path, content: &str) -> ErgonResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| ErgonError::Io(format!("创建目标目录失败: {e}")))?;
    }

    let tmp_path = path.with_extension("json.tmp");
    {
        let mut file = File::create(&tmp_path)
            .map_err(|e| ErgonError::Io(format!("创建临时文件失败: {e}")))?;
        file.write_all(content.as_bytes())
            .map_err(|e| ErgonError::Io(format!("写入临时文件失败: {e}")))?;
        file.sync_all()
            .map_err(|e| ErgonError::Io(format!("刷盘临时文件失败: {e}")))?;
    }

    let src_w = to_wide_null(&tmp_path.to_string_lossy());
    let dst_w = to_wide_null(&path.to_string_lossy());
    // SAFETY: src_w 与 dst_w 为有效 NUL 结尾宽字符路径，以原子替换标志完成无损落盘
    let res = unsafe {
        MoveFileExW(
            as_pcwstr(&src_w),
            as_pcwstr(&dst_w),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp_path);
        return Err(ErgonError::platform(
            "MoveFileExW",
            Some(e.code().0 as u32),
            e.message(),
        ));
    }
    Ok(())
}

/// 加载、迁移并在损坏时自动备份自愈配置文件
pub fn load_or_init_config(
    paths: &AppPaths,
    clock: &dyn Clock,
    logger: &AsyncLogger,
) -> AppConfig {
    if !paths.config_path.exists() {
        let defaults = AppConfig::default();
        if let Err(e) = save_config(paths, &defaults) {
            logger.log(
                LogLevel::Warn,
                LogDomain::Config,
                &format!("init_default_save_failed err={e}"),
            );
        } else {
            logger.log(
                LogLevel::Info,
                LogDomain::Config,
                &format!("created_default path={}", paths.config_path.display()),
            );
        }
        return defaults;
    }

    match fs::read_to_string(&paths.config_path) {
        Ok(raw) => match ConfigMigrator::parse_and_migrate(&raw) {
            Ok(outcome) => {
                logger.log(
                    LogLevel::Info,
                    LogDomain::Config,
                    &format!(
                        "loaded schema_from={} schema_to={} needs_save={}",
                        outcome.original_schema_version,
                        outcome.config.schema_version,
                        outcome.needs_save
                    ),
                );
                if outcome.needs_save {
                    if let Err(e) = save_config(paths, &outcome.config) {
                        logger.log(
                            LogLevel::Warn,
                            LogDomain::Config,
                            &format!("migrated_save_failed err={e}"),
                        );
                    }
                }
                outcome.config
            }
            Err(e) => {
                // 损坏配置自愈：备份原文件后回退默认配置，绝不导致闪退
                let stamp = clock.local_datetime().format_file_stamp();
                let backup_name = format!("config.corrupted_{stamp}.json");
                let backup_path = paths.data_dir.join(backup_name);
                let _ = fs::rename(&paths.config_path, &backup_path);
                logger.log(
                    LogLevel::Error,
                    LogDomain::Config,
                    &format!(
                        "corrupted_config_recovered backup={} err={e}",
                        backup_path.display()
                    ),
                );
                let defaults = AppConfig::default();
                let _ = save_config(paths, &defaults);
                defaults
            }
        },
        Err(e) => {
            logger.log(
                LogLevel::Error,
                LogDomain::Config,
                &format!("read_config_failed fallback_default err={e}"),
            );
            AppConfig::default()
        }
    }
}

/// 校验并原子保存配置文件
pub fn save_config(paths: &AppPaths, config: &AppConfig) -> ErgonResult<()> {
    let mut clean = config.clone();
    clean.sanitize();
    let json = clean.to_pretty_json()?;
    atomic_write_utf8(&paths.config_path, &json)
}

/// 调用 Windows 资源管理器打开指定本地目录或文件
pub fn open_in_explorer(path: &Path) -> ErgonResult<()> {
    let verb = to_wide_null("open");
    let target = to_wide_null(&path.to_string_lossy());
    // SAFETY: verb 与 target 为有效 NUL 结尾宽字符指针，打开本地文件夹不触发外部执行漏洞
    let ret = unsafe {
        ShellExecuteW(
            None,
            as_pcwstr(&verb),
            as_pcwstr(&target),
            None,
            None,
            SW_SHOWNORMAL,
        )
    };
    if (ret.0 as isize) <= 32 {
        return Err(ErgonError::platform(
            "ShellExecuteW",
            Some(ret.0 as u32),
            format!("无法打开路径 {}", path.display()),
        ));
    }
    Ok(())
}
