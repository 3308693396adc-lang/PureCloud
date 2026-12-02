# 自动从 GitHub 下载最新版 OpenList 官方精简内核（Windows amd64 与 Android arm64）
param(
    [switch]$Force
)

$ErrorActionPreference = "Stop"
$ProjectRoot = Split-Path -Parent $PSScriptRoot
$CacheDir = Join-Path $ProjectRoot ".cache\openlist-downloads"
$WinBinDir = Join-Path $ProjectRoot "src-tauri\binaries"
$ReleaseDir = Join-Path $ProjectRoot "Release"
$AndroidPrestageDir = Join-Path $ProjectRoot "src-tauri\binaries\android\arm64-v8a"
$AndroidJniDir = Join-Path $ProjectRoot "src-tauri\gen\android\app\src\main\jniLibs\arm64-v8a"

foreach ($d in @($CacheDir, $WinBinDir, $ReleaseDir, $AndroidPrestageDir, "$ReleaseDir\data")) {
    if (-not (Test-Path $d)) {
        New-Item -ItemType Directory -Force -Path $d | Out-Null
    }
}

# 读取 Windows 系统代理加速 GitHub 下载
$ProxyUri = $null
try {
    $reg = Get-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Internet Settings" -ErrorAction SilentlyContinue
    if ($reg -and $reg.ProxyEnable -eq 1 -and $reg.ProxyServer) {
        $raw = $reg.ProxyServer.ToString().Trim()
        if ($raw -match "https?=([^;]+)") {
            $raw = $Matches[1]
        }
        if ($raw -notmatch "^https?://") {
            $ProxyUri = "http://$raw"
        } else {
            $ProxyUri = $raw
        }
        Write-Host "[OpenList Fetch] 检测到系统代理: $ProxyUri"
    }
} catch {}

$Headers = @{ "User-Agent" = "CloudGlass-Builder/1.0" }
$InvokeArgs = @{
    Headers = $Headers
    TimeoutSec = 30
}
if ($ProxyUri) {
    $InvokeArgs["Proxy"] = $ProxyUri
}

Write-Host "[OpenList Fetch] 正在查询 OpenListTeam/OpenList 最新 Release..."
$ReleaseInfo = Invoke-RestMethod -Uri "https://api.github.com/repos/OpenListTeam/OpenList/releases/latest" @InvokeArgs
$Tag = $ReleaseInfo.tag_name
Write-Host "[OpenList Fetch] 最新版本: $Tag"

$WinAsset = $ReleaseInfo.assets | Where-Object { $_.name -eq "openlist-windows-amd64-lite.zip" } | Select-Object -First 1
$AndroidAsset = $ReleaseInfo.assets | Where-Object { $_.name -eq "openlist-android-arm64-lite.tar.gz" } | Select-Object -First 1

if (-not $WinAsset -or -not $AndroidAsset) {
    throw "未能在 Release $Tag 中找到 openlist-windows-amd64-lite.zip 或 openlist-android-arm64-lite.tar.gz"
}

function Download-Asset($Asset, $DestFile) {
    if ((Test-Path $DestFile) -and (-not $Force)) {
        $len = (Get-Item $DestFile).Length
        if ($len -eq $Asset.size) {
            Write-Host "[OpenList Fetch] 已缓存且大小校验一致: $($Asset.name) ($len bytes)"
            return
        }
    }
    Write-Host "[OpenList Fetch] 下载 $($Asset.name) ($([math]::Round($Asset.size/1MB, 2)) MB)..."
    $dlArgs = @{
        Uri = $Asset.browser_download_url
        OutFile = $DestFile
        Headers = $Headers
    }
    if ($ProxyUri) {
        $dlArgs["Proxy"] = $ProxyUri
    }
    Invoke-WebRequest @dlArgs
    $actual = (Get-Item $DestFile).Length
    if ($actual -ne $Asset.size) {
        throw "下载文件大小不匹配: 期望 $($Asset.size), 实际 $actual"
    }
}

# 1. 下载并部署 Windows amd64 lite
$WinZip = Join-Path $CacheDir "$Tag-$($WinAsset.name)"
Download-Asset $WinAsset $WinZip

$WinExtractDir = Join-Path $CacheDir "extract-win"
if (Test-Path $WinExtractDir) { Remove-Item -Recurse -Force $WinExtractDir }
Expand-Archive -Path $WinZip -DestinationPath $WinExtractDir -Force

$WinExe = Get-ChildItem -Path $WinExtractDir -Filter "openlist*.exe" -Recurse | Select-Object -First 1
if (-not $WinExe) { throw "解压后未找到 openlist.exe" }

Copy-Item -Path $WinExe.FullName -Destination (Join-Path $WinBinDir "openlist.exe") -Force
Copy-Item -Path $WinExe.FullName -Destination (Join-Path $WinBinDir "openlist-x86_64-pc-windows-msvc.exe") -Force
Copy-Item -Path $WinExe.FullName -Destination (Join-Path $ReleaseDir "openlist.exe") -Force
Write-Host "[OpenList Fetch] Windows 内核已部署至 src-tauri\binaries\openlist.exe 与 Release\openlist.exe"

# 2. 下载并部署 Android arm64 lite
$AndroidTarGz = Join-Path $CacheDir "$Tag-$($AndroidAsset.name)"
Download-Asset $AndroidAsset $AndroidTarGz

$AndroidExtractDir = Join-Path $CacheDir "extract-android"
if (Test-Path $AndroidExtractDir) { Remove-Item -Recurse -Force $AndroidExtractDir }
New-Item -ItemType Directory -Force -Path $AndroidExtractDir | Out-Null

& tar -xzf $AndroidTarGz -C $AndroidExtractDir
if ($LASTEXITCODE -ne 0) { throw "解压 Android tar.gz 失败" }

$AndroidBin = Get-ChildItem -Path $AndroidExtractDir -File -Recurse | Where-Object { $_.Name -match "^openlist" } | Select-Object -First 1
if (-not $AndroidBin) { throw "解压后未找到 Android openlist 二进制文件" }

Copy-Item -Path $AndroidBin.FullName -Destination (Join-Path $AndroidPrestageDir "libopenlist.so") -Force
if (Test-Path (Split-Path $AndroidJniDir -Parent)) {
    if (-not (Test-Path $AndroidJniDir)) {
        New-Item -ItemType Directory -Force -Path $AndroidJniDir | Out-Null
    }
    Copy-Item -Path $AndroidBin.FullName -Destination (Join-Path $AndroidJniDir "libopenlist.so") -Force
    Write-Host "[OpenList Fetch] Android 内核已同步至 jniLibs\arm64-v8a\libopenlist.so"
}
Write-Host "[OpenList Fetch] Android 内核已部署至 src-tauri\binaries\android\arm64-v8a\libopenlist.so"

# 验证 Windows 内核版本输出
$VerOut = & (Join-Path $ReleaseDir "openlist.exe") version
Write-Host "[OpenList Fetch] 内核版本校验输出:`n$VerOut"
Write-Host ($Tag) | Set-Content -Path (Join-Path $WinBinDir "OPENLIST_VERSION.txt") -Encoding UTF8
