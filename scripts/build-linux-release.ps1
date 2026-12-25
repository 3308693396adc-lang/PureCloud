param(
    [switch]$SkipTests,
    [switch]$ReuseLatestBuildCode,
    [string]$Note = "purecloud_linux_release"
)

# =============================================================================
# PureCloud Linux amd64 正式发布门禁构建脚本 (.deb + 内嵌 OpenList/Tailscale + L2 门禁)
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

$ErrorActionPreference = "Continue"

function Assert-Ok([string]$Step) {
    if ($LASTEXITCODE -ne 0) {
        throw "[PureCloud Linux Release] $Step 失败 (exit=$LASTEXITCODE)"
    }
}

function ConvertTo-WslPath([string]$WinPath) {
    $resolved = [System.IO.Path]::GetFullPath($WinPath)
    if ($resolved -match '^([A-Za-z]):\\(.*)$') {
        $drv = $Matches[1].ToLowerInvariant()
        $rest = $Matches[2] -replace '\\', '/'
        return "/mnt/$drv/$rest"
    }
    throw "无法转换为 WSL 路径: $WinPath"
}

# 1. 前置 Tier 3 全量静态分析、Clippy、Rust/Go/前端测试与反作弊守卫
if (-not $SkipTests) {
    if (-not $env:PURE_SERIES_TEST_FIXTURE_ROOT) {
        $defaultFixture = "F:\.pc-test-fixture"
        New-Item -ItemType Directory -Force -Path $defaultFixture | Out-Null
        foreach ($sub in @("bin", "temp", "webview2", "tsnet_state")) {
            New-Item -ItemType Directory -Force -Path (Join-Path $defaultFixture "data\$sub") | Out-Null
        }
        $env:PURE_SERIES_TEST_FIXTURE_ROOT = $defaultFixture
    }
    if (-not $env:PURE_SERIES_GOLDEN_DIR) {
        $env:PURE_SERIES_GOLDEN_DIR = Join-Path $workspaceRoot "contracts\golden_fixtures"
    }
    Write-Host "==> [1/6] 运行 PureCloud Tier 3 全量测试与反作弊门禁..." -ForegroundColor Cyan
    & powershell -ExecutionPolicy Bypass -File $verifyScript -Project cloud -Tier 3
    Assert-Ok "Tier 3 全量测试与守卫"
}

# 2. 获取或原子分配单调递增构建号
$historyFile = Join-Path $repoRoot "Release\build_history.json"
if ($ReuseLatestBuildCode -and (Test-Path $historyFile)) {
    $hist = Get-Content $historyFile -Raw -Encoding UTF8 | ConvertFrom-Json
    $linuxBuildCode = [int]$hist.last_windows_build
    Write-Host "==> [2/6] 复用当前最新桌面构建号 build=$linuxBuildCode" -ForegroundColor Green
} else {
    Write-Host "==> [2/6] 原子分配严格单调递增构建号..." -ForegroundColor Cyan
    $allocRaw = & python $identityGuard reserve-build --root $workspaceRoot --app cloud --version "1.0.0" --note $Note
    Assert-Ok "reserve-build"
    $alloc = $allocRaw | ConvertFrom-Json
    $linuxBuildCode = [int]$alloc.windows_build_number
    Write-Host "    -> 已分配构建号 build=$linuxBuildCode (android_vc=$($alloc.android_version_code))" -ForegroundColor Green
}

Push-Location $repoRoot
try {
    # 3. 构建前端生产 dist
    Write-Host "==> [3/6] 构建前端生产包 (pnpm build)..." -ForegroundColor Cyan
    & pnpm build
    Assert-Ok "pnpm build"

    # 4a. 编译精简版 Linux amd64 OpenList 内核
    Write-Host "==> [4a/6] 编译精简版 Linux amd64 OpenList 内核..." -ForegroundColor Cyan
    $slimScript = Join-Path $PSScriptRoot "build-openlist-slim.ps1"
    & powershell -ExecutionPolicy Bypass -File $slimScript -LinuxOnly -SkipSmokeTest
    Assert-Ok "build-openlist-slim.ps1 -LinuxOnly"
    $linuxOpenListBin = Join-Path $repoRoot ".cache\openlist-slim-out\openlist-linux-amd64-slim"
    if (-not (Test-Path $linuxOpenListBin)) {
        throw "未找到编译产出的 Linux OpenList 内核: $linuxOpenListBin"
    }

    # 4b. 编译 Linux amd64 用户态 Tailscale 引擎 (tsbridge)
    Write-Host "==> [4b/6] 编译 Linux amd64 用户态 Tailscale 引擎 (tsbridge)..." -ForegroundColor Cyan
    $linuxTsBridgeBin = Join-Path $repoRoot ".cache\openlist-slim-out\tsbridge-linux-amd64"
    Push-Location (Join-Path $repoRoot "tsbridge")
    try {
        $env:GOOS = "linux"
        $env:GOARCH = "amd64"
        $env:CGO_ENABLED = "0"
        Remove-Item Env:\CC -ErrorAction SilentlyContinue
        Remove-Item Env:\CGO_LDFLAGS -ErrorAction SilentlyContinue
        $omitTags = "ts_omit_aws,ts_omit_bird,ts_omit_capture,ts_omit_completion,ts_omit_completion_scripts,ts_omit_desktop_sessions,ts_omit_kube,ts_omit_ssh,ts_omit_tap,ts_omit_wakeonlan"
        & go build -mod=readonly -buildvcs=false -trimpath -tags $omitTags -ldflags="-s -w" -o $linuxTsBridgeBin .
        if ($LASTEXITCODE -ne 0) {
            & go build -mod=readonly -buildvcs=false -trimpath -ldflags="-s -w" -o $linuxTsBridgeBin .
            Assert-Ok "go build tsbridge linux/amd64"
        }
    } finally {
        Pop-Location
    }
} finally {
    Pop-Location
}

# 5. 调用 WSL Ubuntu 原生编译 Tauri v2 Linux 主程序并打包 .deb
Write-Host "==> [5/6] 在 WSL Ubuntu 原生环境构建 Tauri Linux Release 并封装 .deb..." -ForegroundColor Cyan
$stagingDir = Join-Path $repoRoot ".cache\linux-release-staging"
$evidenceDir = Join-Path $stagingDir "evidence-build$linuxBuildCode"
New-Item -ItemType Directory -Force -Path $stagingDir, $evidenceDir | Out-Null
$stagedDeb = Join-Path $stagingDir "PureCloud-linux-amd64.deb"
if (Test-Path $stagedDeb) {
    Remove-Item -LiteralPath $stagedDeb -Force
}

# 确保 shell 脚本为纯 LF 行尾
$shFile = Join-Path $PSScriptRoot "build-linux.sh"
$shRaw = [System.IO.File]::ReadAllText($shFile, [System.Text.Encoding]::UTF8) -replace "`r`n", "`n"
[System.IO.File]::WriteAllText($shFile, $shRaw, (New-Object System.Text.UTF8Encoding($false)))

$wslSh = ConvertTo-WslPath $shFile
$wslOl = ConvertTo-WslPath $linuxOpenListBin
$wslTs = ConvertTo-WslPath $linuxTsBridgeBin
$wslDeb = ConvertTo-WslPath $stagedDeb
$wslEv = ConvertTo-WslPath $evidenceDir

& wsl -d Ubuntu -- bash "$wslSh" "$linuxBuildCode" "$wslOl" "$wslTs" "$wslDeb" "$wslEv"
Assert-Ok "WSL build-linux.sh"

# 6. 执行 L2 发布身份与纯净载荷门禁校验，并原子归档至 Release\cloud
Write-Host "==> [6/6] 执行 L2 Linux .deb 身份与纯净载荷门禁校验..." -ForegroundColor Cyan
& python $identityGuard verify-payload --root $workspaceRoot --app cloud --path $stagedDeb
Assert-Ok "release_identity_guard verify-payload (.deb)"

$seriesCloudReleaseDir = Join-Path $workspaceRoot "Release\cloud"
$oldArchiveDir = Join-Path $seriesCloudReleaseDir "旧版"
New-Item -ItemType Directory -Force -Path $seriesCloudReleaseDir, $oldArchiveDir | Out-Null

$debName = "PureCloud-linux-amd64.deb"
$destDeb = Join-Path $seriesCloudReleaseDir $debName

# 归档已有旧版 .deb
Get-ChildItem -Path $seriesCloudReleaseDir -File -ErrorAction SilentlyContinue |
    Where-Object { $_.Name -match '^(CloudGlass|PureGlass|PureCloud)(?:[-_.].*)?\.deb$' } |
    ForEach-Object {
        $archiveTarget = Join-Path $oldArchiveDir $_.Name
        if (Test-Path $archiveTarget) {
            $stamp = $_.LastWriteTime.ToString("yyyyMMdd_HHmmss")
            $base = [System.IO.Path]::GetFileNameWithoutExtension($_.Name)
            $ext = [System.IO.Path]::GetExtension($_.Name)
            $archiveTarget = Join-Path $oldArchiveDir "${base}_${stamp}${ext}"
        }
        Move-Item -LiteralPath $_.FullName -Destination $archiveTarget -Force
        Write-Host "[OldArchive] 已归档旧版 Linux 包 -> $(Split-Path -Leaf $archiveTarget)"
    }

$tmpDest = Join-Path $seriesCloudReleaseDir ".$debName.$([guid]::NewGuid().ToString('N')).staging"
Copy-Item -LiteralPath $stagedDeb -Destination $tmpDest -Force
$srcHash = (Get-FileHash -LiteralPath $stagedDeb -Algorithm SHA256).Hash
$tmpHash = (Get-FileHash -LiteralPath $tmpDest -Algorithm SHA256).Hash
if ($srcHash -ne $tmpHash) {
    Remove-Item -LiteralPath $tmpDest -Force -ErrorAction SilentlyContinue
    throw "Linux .deb 暂存 SHA-256 校验不一致"
}
Move-Item -LiteralPath $tmpDest -Destination $destDeb -Force

$finalSizeMb = [math]::Round((Get-Item -LiteralPath $destDeb).Length / 1MB, 2)
Write-Host "`n[SeriesRelease] PureCloud Linux 安装包已就位:" -ForegroundColor Green
Write-Host "  路径:    $destDeb"
Write-Host "  大小:    $finalSizeMb MB"
Write-Host "  版本:    1.0.0+$linuxBuildCode"
Write-Host "  SHA-256: $($srcHash.ToLowerInvariant())"
