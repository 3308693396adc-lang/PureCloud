# PureCloud 统一构建与运行环境变量注入脚本（严格固定在 F 盘，防污染 C 盘）
# 注意：保持 Continue 避免 cargo / pnpm 正常 stderr 进度输出触发 PowerShell 假异常，由调用方显式校验 $LASTEXITCODE。
$ErrorActionPreference = "Continue"

$env:JAVA_HOME = "F:\dev\jdk17"
$env:ANDROID_HOME = "F:\dev\android-sdk"
$env:ANDROID_SDK_ROOT = "F:\dev\android-sdk"
$env:NDK_HOME = "F:\dev\android-sdk\ndk\28.2.13676358"
$env:GRADLE_USER_HOME = "F:\dev\.gradle"
$env:CARGO_TARGET_DIR = Join-Path (Split-Path -Parent $PSScriptRoot) "src-tauri\target"
$env:GOROOT = "F:\dev\go"
$env:GOPATH = "F:\dev\go-cache\gopath"
$env:GOCACHE = "F:\dev\go-cache\build"
$env:GOMODCACHE = "F:\dev\go-cache\pkg\mod"
$env:GOTMPDIR = "F:\dev\go-cache\tmp"

# 若系统开启了本地代理，自动为 Cargo 注入 CARGO_HTTP_PROXY 加速 crates.io 拉取
try {
    $reg = Get-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Internet Settings" -ErrorAction SilentlyContinue
    if ($reg -and $reg.ProxyEnable -eq 1 -and $reg.ProxyServer) {
        $px = $reg.ProxyServer.ToString().Trim()
        if ($px -notmatch "^https?://") { $px = "http://$px" }
        $env:CARGO_HTTP_PROXY = $px
        $env:HTTP_PROXY = $px
        $env:HTTPS_PROXY = $px
        $uri = [System.Uri]$px
        $jvmProxy = "-Dhttp.proxyHost=$($uri.Host) -Dhttp.proxyPort=$($uri.Port) -Dhttps.proxyHost=$($uri.Host) -Dhttps.proxyPort=$($uri.Port)"
        $env:GRADLE_OPTS = $jvmProxy
        $env:JAVA_TOOL_OPTIONS = $jvmProxy
    }
} catch {}

if (-not (Test-Path $env:GRADLE_USER_HOME)) {
    New-Item -ItemType Directory -Force -Path $env:GRADLE_USER_HOME | Out-Null
}

$extraPaths = @(
    "$env:JAVA_HOME\bin",
    "$env:ANDROID_HOME\platform-tools",
    "$env:ANDROID_HOME\cmdline-tools\latest\bin",
    "$env:NDK_HOME\toolchains\llvm\prebuilt\windows-x86_64\bin",
    "$env:GOROOT\bin",
    "C:\Users\33086\.cargo\bin"
)
foreach ($p in $extraPaths) {
    if ((Test-Path $p) -and ($env:PATH -notlike "*$p*")) {
        $env:PATH = "$env:PATH;$p"
    }
}

$ndkLlvmBin = "$env:NDK_HOME\toolchains\llvm\prebuilt\windows-x86_64\bin"
if (Test-Path "$ndkLlvmBin\aarch64-linux-android24-clang.cmd") {
    $env:CC_aarch64_linux_android = "$ndkLlvmBin\aarch64-linux-android24-clang.cmd"
    $env:CXX_aarch64_linux_android = "$ndkLlvmBin\aarch64-linux-android24-clang++.cmd"
    $env:AR_aarch64_linux_android = "$ndkLlvmBin\llvm-ar.exe"
    $env:CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER = "$ndkLlvmBin\aarch64-linux-android24-clang.cmd"
}

Write-Host "[CloudGlass Env] JAVA_HOME=$env:JAVA_HOME"
Write-Host "[CloudGlass Env] ANDROID_HOME=$env:ANDROID_HOME"
Write-Host "[CloudGlass Env] NDK_HOME=$env:NDK_HOME"
Write-Host "[CloudGlass Env] GRADLE_USER_HOME=$env:GRADLE_USER_HOME"
