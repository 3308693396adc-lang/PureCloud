param(
    [switch]$SkipCloudSync = $true,
    [switch]$SkipTests,
    [switch]$SkipAndroid,
    [switch]$SkipWindows,
    [string]$Note = "purecloud_release"
)

# =============================================================================
# PureCloud 统一正式发布门禁构建脚本 (Tier 3 + 单调递增 versionCode + L2 身份门禁)
# =============================================================================

$repoRoot = Split-Path -Parent $PSScriptRoot
$workspaceRoot = Split-Path -Parent $repoRoot
$pureEnv = Join-Path $workspaceRoot "scripts\pure-env.ps1"
$verifyScript = Join-Path $workspaceRoot "scripts\verify.ps1"
$identityGuard = Join-Path $workspaceRoot "scripts\release_identity_guard.py"

if (Test-Path $pureEnv) {
    . $pureEnv
}
$localEnv = Join-Path $PSScriptRoot "env.ps1"
if (Test-Path $localEnv) {
    . $localEnv
}

# 覆盖回 Continue 防止 cargo/pnpm stderr 进度条触发假异常，靠 $LASTEXITCODE 严格把关
$ErrorActionPreference = "Continue"

function Assert-Ok([string]$Step) {
    if ($LASTEXITCODE -ne 0) {
        throw "[PureCloud Release] $Step 失败 (exit=$LASTEXITCODE)"
    }
}

# 1. 前置 Tier 3 全量静态分析、Clippy、Rust/Go 单测与反作弊守卫
if (-not $SkipTests) {
    Write-Host "==> [1/5] 运行 PureCloud Tier 3 全量测试与反作弊门禁..." -ForegroundColor Cyan
    & powershell -ExecutionPolicy Bypass -File $verifyScript -Project cloud -Tier 3
    Assert-Ok "Tier 3 全量测试与守卫"
}

# 2. 原子分配严格单调递增 Android versionCode (> 1000000)
Write-Host "==> [2/5] 原子分配严格单调递增构建号..." -ForegroundColor Cyan
$pkgVersion = (Get-Content (Join-Path $repoRoot "package.json") -Raw | ConvertFrom-Json).version
if (-not $pkgVersion) { $pkgVersion = "1.0.1" }
$allocRaw = & python $identityGuard reserve-build --root $workspaceRoot --app cloud --version $pkgVersion --note $Note
Assert-Ok "reserve-build"
$alloc = $allocRaw | ConvertFrom-Json
$env:PURECLOUD_ANDROID_VERSION_CODE = "$($alloc.android_version_code)"
Write-Host "    -> 已分配 Android versionCode=$($alloc.android_version_code), Windows build=$($alloc.windows_build_number)" -ForegroundColor Green

Push-Location $repoRoot
try {
    # 3. 构建前端生产 dist
    Write-Host "==> [3/5] 构建前端生产包 (pnpm build)..." -ForegroundColor Cyan
    & pnpm build
    Assert-Ok "pnpm build"

    # 4. 构建 Windows / Android Release
    if (-not $SkipWindows) {
        Write-Host "==> [4a/5] 构建 Windows 便携 Release (.exe)..." -ForegroundColor Cyan
        & pnpm tauri build --no-bundle
        Assert-Ok "pnpm tauri build --no-bundle"
    }

    if (-not $SkipAndroid) {
        Write-Host "==> [4b/5] 构建 Android Arm64 Release APK (versionCode=$($env:PURECLOUD_ANDROID_VERSION_CODE))..." -ForegroundColor Cyan
        & pnpm tauri android build --apk --target aarch64 --ci
        Assert-Ok "pnpm tauri android build"
    }
} finally {
    Pop-Location
}

# 5. 执行归档发布脚本（内置 L2 release_identity_guard.py 强制校验与旧版归档）
Write-Host "==> [5/5] 执行 L2 发布身份校验与旧版归档替换..." -ForegroundColor Cyan
$archiveScript = Join-Path $PSScriptRoot "archive-release.ps1"
if ($SkipCloudSync) {
    & powershell -ExecutionPolicy Bypass -File $archiveScript -SkipCloudSync
} else {
    & powershell -ExecutionPolicy Bypass -File $archiveScript
}
Assert-Ok "archive-release.ps1"
