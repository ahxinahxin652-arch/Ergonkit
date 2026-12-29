<#
.SYNOPSIS
    Ergonkit Windows 绿色便携版模块化 ZIP 打包脚本
.DESCRIPTION
    将 Release 构建产出的静态 CRT 单文件 Ergonkit.exe 组装为自包含模块化目录并压缩为便携 ZIP：
    - Ergonkit.exe（零外部运行库依赖）
    - .portable（便携同级数据目录标记）
    - logs/（运行日志与诊断快照目录）
    - data/pins/（模块化贴图持久化与贴图分组数据目录）
    输出：dist/Ergonkit-vX.Y.Z-win64-portable.zip
.AUTHOR
    Ahxin
.DATE
    2026-12-29
#>
$ErrorActionPreference = "Stop"

$RepoRoot = Split-Path -Parent $PSScriptRoot
$CargoTomlPath = Join-Path $RepoRoot "Cargo.toml"
$ReleaseExe = Join-Path $RepoRoot "target\release\Ergonkit.exe"

if (-not (Test-Path -LiteralPath $ReleaseExe)) {
    Write-Error "未找到 Release 产物：$ReleaseExe，请先执行 cargo build --release -p ergonkit-app"
    exit 1
}

$CargoText = Get-Content -LiteralPath $CargoTomlPath -Raw -Encoding UTF8
$VersionMatch = [regex]::Match($CargoText, '(?m)^\s*version\s*=\s*"(\d+\.\d+\.\d+)"')
if (-not $VersionMatch.Success) {
    Write-Error "无法从 Cargo.toml 解析版本号"
    exit 1
}
$Version = $VersionMatch.Groups[1].Value

$DistDir = Join-Path $RepoRoot "dist"
$StageRoot = Join-Path $DistDir "Ergonkit-v$Version-win64-portable"
$ZipPath = Join-Path $DistDir "Ergonkit-v$Version-win64-portable.zip"

if (Test-Path -LiteralPath $StageRoot) {
    Remove-Item -LiteralPath $StageRoot -Recurse -Force
}
if (Test-Path -LiteralPath $ZipPath) {
    Remove-Item -LiteralPath $ZipPath -Force
}

New-Item -ItemType Directory -Path (Join-Path $StageRoot "logs") -Force | Out-Null
New-Item -ItemType Directory -Path (Join-Path $StageRoot "data\pins") -Force | Out-Null

Copy-Item -LiteralPath $ReleaseExe -Destination (Join-Path $StageRoot "Ergonkit.exe") -Force
Set-Content -LiteralPath (Join-Path $StageRoot ".portable") -Value "portable=true" -Encoding UTF8
Set-Content -LiteralPath (Join-Path $StageRoot "logs\README.txt") -Value "Ergonkit 运行日志与诊断快照将保存在本目录。" -Encoding UTF8
Set-Content -LiteralPath (Join-Path $StageRoot "data\pins\README.txt") -Value "Ergonkit 贴图持久化与贴图分组数据目录。" -Encoding UTF8
Set-Content -LiteralPath (Join-Path $StageRoot "README.txt") -Value @"
Ergonkit v$Version (Windows x64 绿色便携版)
=========================================
目录结构：
  Ergonkit.exe  - 纯原生单文件主程序（静态 CRT，免安装运行库）
  .portable     - 便携同目录存储标记（删除后将回退至 %LOCALAPPDATA%\Ergonkit）
  config.json   - 首次启动自动生成的全局配置文件
  logs\         - 异步运行日志与诊断快照
  data\pins\    - 贴图与分组持久化数据目录

提示：解压至任意可写目录直接双击 Ergonkit.exe 即可使用。
"@ -Encoding UTF8

Compress-Archive -Path (Join-Path $StageRoot "*") -DestinationPath $ZipPath -CompressionLevel Optimal -Force

$ZipInfo = Get-Item -LiteralPath $ZipPath
$ZipSizeMB = [math]::Round($ZipInfo.Length / 1MB, 2)
$ZipHash = (Get-FileHash -LiteralPath $ZipPath -Algorithm SHA256).Hash

Write-Host "=== Ergonkit 绿色便携包已生成 ===" -ForegroundColor Cyan
Write-Host "产物路径: $ZipPath" -ForegroundColor Green
Write-Host "压缩体积: $ZipSizeMB MB | SHA-256: $ZipHash"
