//! Ergonkit Windows PE 资源与高 DPI 清单嵌入构建脚本
//!
//! @description 从根目录 Cargo.toml 读取 version 与 version_code，动态生成带同步版本号的 PerMonitorV2 清单、
//!              Fluent 风格多尺寸 ICO 图标与 VS_VERSION_INFO 资源文件，并调用 rc.exe 编译链接至 Ergonkit.exe
//! @author Ahxin
//! @date 2026-12-28

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let manifest_dir = match env::var("CARGO_MANIFEST_DIR") {
        Ok(v) => PathBuf::from(v),
        Err(e) => panic!("无法读取 CARGO_MANIFEST_DIR: {e}"),
    };
    let repo_root = match manifest_dir.parent().and_then(Path::parent) {
        Some(p) => p.to_path_buf(),
        None => panic!("无法定位 Workspace 根目录"),
    };
    let root_cargo = repo_root.join("Cargo.toml");
    let manifest_src = repo_root.join("assets").join("manifests").join("ergonkit.manifest");
    let locales_dir = repo_root.join("assets").join("locales");
    let locale_entries: [(u16, &str); 5] = [
        (201, "en.lang"),
        (202, "zh-CN.lang"),
        (203, "zh-TW.lang"),
        (204, "ja.lang"),
        (205, "ko.lang"),
    ];

    println!("cargo:rerun-if-changed={}", root_cargo.display());
    println!("cargo:rerun-if-changed={}", manifest_src.display());
    println!("cargo:rerun-if-changed=build.rs");
    for (_, file) in &locale_entries {
        println!("cargo:rerun-if-changed={}", locales_dir.join(file).display());
    }

    let cargo_text = match fs::read_to_string(&root_cargo) {
        Ok(t) => t,
        Err(e) => panic!("读取根 Cargo.toml 失败: {e}"),
    };
    let (major, minor, patch) = parse_workspace_version(&cargo_text);
    let version_code = parse_version_code(&cargo_text);
    let full_version = format!("{major}.{minor}.{patch}.{version_code}");

    println!("cargo:rustc-env=ERGONKIT_VERSION={major}.{minor}.{patch}");
    println!("cargo:rustc-env=ERGONKIT_VERSION_CODE={version_code}");
    println!("cargo:rustc-env=ERGONKIT_FULL_VERSION={full_version}");

    let out_dir = match env::var("OUT_DIR") {
        Ok(v) => PathBuf::from(v),
        Err(e) => panic!("无法读取 OUT_DIR: {e}"),
    };

    // 1. 生成版本号同步后的 PerMonitorV2 清单
    let raw_manifest = match fs::read_to_string(&manifest_src) {
        Ok(t) => t,
        Err(e) => panic!("读取 ergonkit.manifest 失败: {e}"),
    };
    let patched_manifest = replace_manifest_version(&raw_manifest, &full_version);
    let out_manifest = out_dir.join("ergonkit.manifest");
    if let Err(e) = fs::write(&out_manifest, patched_manifest.as_bytes()) {
        panic!("写入同步清单失败: {e}");
    }

    // 2. 生成高清晰 Fluent 风格 ICO 图标（含 16x16 与 32x32 两个尺寸）
    let out_ico = out_dir.join("ergonkit.ico");
    let ico_bytes = generate_app_ico();
    if let Err(e) = fs::write(&out_ico, ico_bytes) {
        panic!("写入应用图标失败: {e}");
    }

    // 3. 拼装独立 RCDATA 多语言资源条目（每种语言独立资源 ID，Windows 按需惰性分页，未选语言不入内存）
    let mut locale_rc_lines = String::new();
    for (res_id, file) in &locale_entries {
        let locale_path = locales_dir.join(file);
        if !locale_path.is_file() {
            panic!("缺少语言资源文件: {}", locale_path.display());
        }
        locale_rc_lines.push_str(&format!(
            "{res_id} RCDATA \"{path}\"\n",
            path = escape_rc_path(&locale_path)
        ));
    }

    // 4. 生成 Win32 资源脚本 .rc（内嵌 VERSIONINFO + RT_MANIFEST + 主图标 + 独立多语言 RCDATA）
    let rc_content = format!(
        r#"#pragma code_page(65001)

1 ICON "{ico}"
1 24 "{manifest}"
{locale_rc}

1 VERSIONINFO
FILEVERSION {major},{minor},{patch},{version_code}
PRODUCTVERSION {major},{minor},{patch},{version_code}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904B0"
        BEGIN
            VALUE "CompanyName", "Ahxin"
            VALUE "FileDescription", "Ergonkit - Native Windows Productivity Toolkit"
            VALUE "FileVersion", "{full_version}"
            VALUE "InternalName", "Ergonkit"
            VALUE "LegalCopyright", "Copyright (c) 2026 Ahxin"
            VALUE "OriginalFilename", "Ergonkit.exe"
            VALUE "ProductName", "Ergonkit"
            VALUE "ProductVersion", "{full_version}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 1200
    END
END
"#,
        ico = escape_rc_path(&out_ico),
        manifest = escape_rc_path(&out_manifest),
        locale_rc = locale_rc_lines,
        major = major,
        minor = minor,
        patch = patch,
        version_code = version_code,
        full_version = full_version
    );

    let out_rc = out_dir.join("ergonkit.rc");
    let out_res = out_dir.join("ergonkit.res");
    if let Err(e) = fs::write(&out_rc, rc_content.as_bytes()) {
        panic!("写入 ergonkit.rc 失败: {e}");
    }

    // 4. 调用 rc.exe 编译 .res 并链接进 Ergonkit.exe
    let rc_exe = find_rc_exe();
    let status = Command::new(&rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&out_res)
        .arg(&out_rc)
        .status();

    match status {
        Ok(s) if s.success() => {}
        Ok(s) => panic!("rc.exe 编译资源失败，退出码: {s}"),
        Err(e) => panic!("无法启动 rc.exe ({}): {e}", rc_exe.display()),
    }

    println!("cargo:rustc-link-arg-bin=Ergonkit={}", out_res.display());
}

fn parse_workspace_version(text: &str) -> (u16, u16, u16) {
    let mut in_pkg = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_pkg = trimmed == "[workspace.package]";
            continue;
        }
        if in_pkg && trimmed.starts_with("version") {
            if let Some(val) = trimmed.split('=').nth(1) {
                let cleaned = val.trim().trim_matches('"');
                let mut parts = cleaned.split('.');
                let major = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
                let minor = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
                let patch = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
                return (major, minor, patch);
            }
        }
    }
    panic!("无法从根 Cargo.toml 的 [workspace.package] 解析 version");
}

fn parse_version_code(text: &str) -> u16 {
    let mut in_meta = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_meta = trimmed == "[workspace.metadata.ergonkit]";
            continue;
        }
        if in_meta && trimmed.starts_with("version_code") {
            if let Some(val) = trimmed.split('=').nth(1) {
                if let Ok(code) = val.trim().parse::<u16>() {
                    return code;
                }
            }
        }
    }
    panic!("无法从根 Cargo.toml 的 [workspace.metadata.ergonkit] 解析 version_code");
}

fn replace_manifest_version(raw: &str, full_version: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 16);
    let mut replaced = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if !replaced && trimmed.starts_with("version=\"") && trimmed.ends_with('"') {
            let indent_len = line.len() - line.trim_start().len();
            out.push_str(&line[..indent_len]);
            out.push_str("version=\"");
            out.push_str(full_version);
            out.push_str("\"\r\n");
            replaced = true;
        } else {
            out.push_str(line);
            out.push_str("\r\n");
        }
    }
    out
}

fn escape_rc_path(path: &Path) -> String {
    path.display().to_string().replace('\\', "\\\\")
}

fn find_rc_exe() -> PathBuf {
    if let Ok(sdk_bin) = env::var("WindowsSdkBinPath") {
        let candidate = PathBuf::from(sdk_bin).join("x64").join("rc.exe");
        if candidate.is_file() {
            return candidate;
        }
    }
    if let (Ok(sdk_dir), Ok(sdk_ver)) = (env::var("WindowsSdkDir"), env::var("WindowsSDKVersion")) {
        let ver = sdk_ver.trim_end_matches('\\');
        let candidate = PathBuf::from(sdk_dir)
            .join("bin")
            .join(ver)
            .join("x64")
            .join("rc.exe");
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from("rc.exe")
}

/// 生成 32-bit BGRA 双尺寸（16x16 & 32x32）Fluent 现代圆角图标
fn generate_app_ico() -> Vec<u8> {
    let img16 = render_icon_dib(16);
    let img32 = render_icon_dib(32);

    let mut out = Vec::with_capacity(6 + 32 + img16.len() + img32.len());
    // ICONDIR
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // type = 1 (ICO)
    out.extend_from_slice(&2u16.to_le_bytes()); // count = 2

    let offset16 = (6 + 16 * 2) as u32;
    let offset32 = offset16 + img16.len() as u32;

    write_dir_entry(&mut out, 16, img16.len() as u32, offset16);
    write_dir_entry(&mut out, 32, img32.len() as u32, offset32);
    out.extend_from_slice(&img16);
    out.extend_from_slice(&img32);
    out
}

fn write_dir_entry(out: &mut Vec<u8>, size: u8, bytes_in_res: u32, offset: u32) {
    out.push(size);
    out.push(size);
    out.push(0); // color count
    out.push(0); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&32u16.to_le_bytes()); // bit count
    out.extend_from_slice(&bytes_in_res.to_le_bytes());
    out.extend_from_slice(&offset.to_le_bytes());
}

fn render_icon_dib(size: u32) -> Vec<u8> {
    let w = size as usize;
    let h = size as usize;
    let mask_row_bytes = (w.div_ceil(32)) * 4;
    let pixel_bytes = w * h * 4;
    let mask_bytes = mask_row_bytes * h;

    let mut dib = Vec::with_capacity(40 + pixel_bytes + mask_bytes);
    // BITMAPINFOHEADER (40 bytes)
    dib.extend_from_slice(&40u32.to_le_bytes());
    dib.extend_from_slice(&(w as i32).to_le_bytes());
    dib.extend_from_slice(&((h * 2) as i32).to_le_bytes()); // XOR + AND mask height
    dib.extend_from_slice(&1u16.to_le_bytes());
    dib.extend_from_slice(&32u16.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    dib.extend_from_slice(&((pixel_bytes + mask_bytes) as u32).to_le_bytes());
    dib.extend_from_slice(&0i32.to_le_bytes());
    dib.extend_from_slice(&0i32.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes());

    let s = size as f32;
    let radius = s * 0.24;
    let pad = s * 0.06;

    // DIB 像素自底向上存储
    for y_rev in 0..h {
        let y = (h - 1 - y_rev) as f32 + 0.5;
        for x_i in 0..w {
            let x = x_i as f32 + 0.5;
            let (r, g, b, a) = sample_badge_pixel(x, y, s, pad, radius);
            dib.push(b);
            dib.push(g);
            dib.push(r);
            dib.push(a);
        }
    }

    // AND 掩码全部置 0（使用 32-bit Alpha 通道）
    dib.resize(dib.len() + mask_bytes, 0u8);
    dib
}

fn sample_badge_pixel(x: f32, y: f32, s: f32, pad: f32, radius: f32) -> (u8, u8, u8, u8) {
    let half = s * 0.5 - pad;
    let cx = (x - s * 0.5).abs() - (half - radius);
    let cy = (y - s * 0.5).abs() - (half - radius);
    let dist = (cx.max(0.0).hypot(cy.max(0.0))) + cx.max(cy).min(0.0) - radius;

    if dist > 0.75 {
        return (0, 0, 0, 0);
    }
    let alpha = ((0.75 - dist).clamp(0.0, 1.0) * 255.0) as u8;

    // Fluent 科技蓝青对角渐变背景
    let t = ((x + y) / (2.0 * s)).clamp(0.0, 1.0);
    let bg_r = (14.0 + t * 24.0) as u8;
    let bg_g = (118.0 + t * 62.0) as u8;
    let bg_b = (218.0 + t * 26.0) as u8;

    // 居中几何字母 "E" 标识（纯白锐利线条）
    let nx = x / s;
    let ny = y / s;
    let in_spine = (0.28..=0.41).contains(&nx) && (0.24..=0.76).contains(&ny);
    let in_top = (0.28..=0.72).contains(&nx) && (0.24..=0.35).contains(&ny);
    let in_mid = (0.28..=0.65).contains(&nx) && (0.45..=0.55).contains(&ny);
    let in_bot = (0.28..=0.72).contains(&nx) && (0.65..=0.76).contains(&ny);

    if in_spine || in_top || in_mid || in_bot {
        (250, 253, 255, alpha)
    } else {
        (bg_r, bg_g, bg_b, alpha)
    }
}
