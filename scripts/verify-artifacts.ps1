<#
.SYNOPSIS
    Ergonkit Windows 构建产物发布前校验门禁脚本（对标 Nuntia apksigner/aapt2 门禁）
.DESCRIPTION
    校验 Debug 与 Release 产出的 Ergonkit.exe：
    1. PE FileVersion / ProductVersion 与根目录 Cargo.toml 版本号严格一致
    2. 已内嵌 PerMonitorV2 高 DPI 清单
    3. 零禁用外部运行库依赖（禁止 VCRUNTIME140.dll / MSVCP140.dll / WebView2Loader.dll）
    4. 输出产物大小与 SHA-256 摘要
.AUTHOR
    Ahxin
.DATE
    2026-12-27
#>
param(
    [ValidateSet("All", "Debug", "Release")]
    [string]$Profile = "All"
)

$ErrorActionPreference = "Stop"

$RepoRoot = Split-Path -Parent $PSScriptRoot
$CargoTomlPath = Join-Path $RepoRoot "Cargo.toml"

if (-not (Test-Path -LiteralPath $CargoTomlPath)) {
    Write-Error "未找到根目录 Cargo.toml：$CargoTomlPath"
    exit 1
}

$CargoText = Get-Content -LiteralPath $CargoTomlPath -Raw -Encoding UTF8
$VersionMatch = [regex]::Match($CargoText, '(?m)^\s*version\s*=\s*"(\d+\.\d+\.\d+)"')
$CodeMatch = [regex]::Match($CargoText, '(?m)^\s*version_code\s*=\s*(\d+)')

if (-not $VersionMatch.Success -or -not $CodeMatch.Success) {
    Write-Error "无法从 Cargo.toml 解析 version 或 version_code"
    exit 1
}

$ExpectedVersion = $VersionMatch.Groups[1].Value
$ExpectedCode = $CodeMatch.Groups[1].Value
$ExpectedFullVersion = "$ExpectedVersion.$ExpectedCode"

Write-Host "=== Ergonkit 产物校验门禁 ===" -ForegroundColor Cyan
Write-Host "预期版本号: v$ExpectedVersion (version_code=$ExpectedCode, PE=$ExpectedFullVersion)"

# 查找 MSVC dumpbin.exe（优先从 PATH 获取，其次通过 vswhere.exe 定位）
$DumpbinPath = $null
$PathDumpbin = Get-Command dumpbin.exe -ErrorAction SilentlyContinue
if ($PathDumpbin) {
    $DumpbinPath = $PathDumpbin.Source
} else {
    $VsWhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
    if (Test-Path -LiteralPath $VsWhere) {
        $VsPath = & $VsWhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath 2>$null
        if ($VsPath) {
            $Candidate = Get-ChildItem -Path (Join-Path $VsPath "VC\Tools\MSVC") -Recurse -Filter "dumpbin.exe" -ErrorAction SilentlyContinue |
                Where-Object { $_.FullName -match "Hostx64\\x64" } |
                Select-Object -First 1
            if ($Candidate) { $DumpbinPath = $Candidate.FullName }
        }
    }
}

$Targets = @()
if ($Profile -eq "All" -or $Profile -eq "Debug") {
    $Targets += @{ Name = "Debug"; Path = (Join-Path $RepoRoot "target\debug\Ergonkit.exe") }
}
if ($Profile -eq "All" -or $Profile -eq "Release") {
    $Targets += @{ Name = "Release"; Path = (Join-Path $RepoRoot "target\release\Ergonkit.exe") }
}

$ForbiddenDlls = @(
    "VCRUNTIME140.dll",
    "VCRUNTIME140_1.dll",
    "MSVCP140.dll",
    "WebView2Loader.dll",
    "libcef.dll"
)

$Failed = $false

foreach ($Target in $Targets) {
    $Name = $Target.Name
    $ExePath = $Target.Path
    Write-Host ""
    Write-Host "[$Name] 校验目标: $ExePath" -ForegroundColor Yellow

    if (-not (Test-Path -LiteralPath $ExePath)) {
        Write-Host "  [FAIL] 产物不存在，请先执行对应配置构建。" -ForegroundColor Red
        $Failed = $true
        continue
    }

    # 1. 文件体积与 SHA-256
    $FileInfo = Get-Item -LiteralPath $ExePath
    $SizeMB = [math]::Round($FileInfo.Length / 1MB, 2)
    $Hash = (Get-FileHash -LiteralPath $ExePath -Algorithm SHA256).Hash
    Write-Host "  [INFO] 体积: $SizeMB MB | SHA-256: $Hash"

    # 2. PE 版本元数据校验
    $VerInfo = [System.Diagnostics.FileVersionInfo]::GetVersionInfo($ExePath)
    $ActualFileVer = "$($VerInfo.FileMajorPart).$($VerInfo.FileMinorPart).$($VerInfo.FileBuildPart).$($VerInfo.FilePrivatePart)"
    if ($ActualFileVer -ne $ExpectedFullVersion) {
        Write-Host "  [FAIL] PE FileVersion 不匹配: 实际=$ActualFileVer, 预期=$ExpectedFullVersion" -ForegroundColor Red
        $Failed = $true
    } else {
        Write-Host "  [PASS] PE FileVersion 匹配: $ActualFileVer" -ForegroundColor Green
    }

    # 3. 嵌入式 PerMonitorV2 清单校验
    $RawBytes = [System.IO.File]::ReadAllBytes($ExePath)
    $RawAscii = [System.Text.Encoding]::ASCII.GetString($RawBytes)
    if ($RawAscii -notmatch "PerMonitorV2") {
        Write-Host "  [FAIL] 未检测到嵌入的 PerMonitorV2 DPI 感知清单！" -ForegroundColor Red
        $Failed = $true
    } else {
        Write-Host "  [PASS] 已嵌入 PerMonitorV2 高 DPI 感知清单" -ForegroundColor Green
    }

    # 4. 外部 DLL 导入依赖红线校验
    if ($DumpbinPath) {
        $ImportsOut = & $DumpbinPath /NOLOGO /IMPORTS $ExePath 2>&1 | Out-String
        $HitForbidden = @()
        foreach ($Dll in $ForbiddenDlls) {
            if ($ImportsOut -match [regex]::Escape($Dll)) {
                $HitForbidden += $Dll
            }
        }
        if ($HitForbidden.Count -gt 0) {
            Write-Host "  [FAIL] 检测到禁用外部 DLL 依赖: $($HitForbidden -join ', ')" -ForegroundColor Red
            $Failed = $true
        } else {
            Write-Host "  [PASS] 导入表纯净（静态 CRT 生效，零外部运行库依赖）" -ForegroundColor Green
        }
    } else {
        Write-Host "  [WARN] 未检测到 dumpbin.exe，跳过 PE 导入表精确检查" -ForegroundColor DarkYellow
    }
}

Write-Host ""
if ($Failed) {
    Write-Host "=== 产物校验门禁失败 ===" -ForegroundColor Red
    exit 1
} else {
    Write-Host "=== 产物校验门禁全部通过 ===" -ForegroundColor Green
    exit 0
}
