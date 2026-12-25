param(
    [switch]$SkipCloudSync
)

$ErrorActionPreference = "Stop"
$repoRoot = Split-Path -Parent $PSScriptRoot
$releaseDir = Join-Path $repoRoot "Release"
$seriesCloudReleaseDir = Join-Path (Split-Path -Parent $repoRoot) "Release\cloud"
$oldArchiveDir = Join-Path $seriesCloudReleaseDir "旧版"

New-Item -ItemType Directory -Path $releaseDir -Force | Out-Null
New-Item -ItemType Directory -Path $seriesCloudReleaseDir -Force | Out-Null
New-Item -ItemType Directory -Path $oldArchiveDir -Force | Out-Null

# 1. 校验当前双端编译产物
$builtExe = Join-Path $repoRoot "src-tauri\target\release\purecloud.exe"
if (-not (Test-Path $builtExe)) {
    $legacyExe = Join-Path $repoRoot "src-tauri\target\release\cloudglass.exe"
    if (Test-Path $legacyExe) { $builtExe = $legacyExe }
}
$apkCandidates = @(
    (Join-Path $repoRoot "src-tauri\gen\android\app\build\outputs\apk\arm64\release\app-arm64-release.apk"),
    (Join-Path $repoRoot "src-tauri\gen\android\app\build\outputs\apk\universal\release\app-universal-release.apk")
) | Where-Object { Test-Path $_ } | Sort-Object { (Get-Item $_).LastWriteTime } -Descending
$builtApk = $apkCandidates | Select-Object -First 1

if (-not (Test-Path $builtExe)) {
    throw "未找到 Windows Release 产物: $builtExe"
}
if (-not $builtApk) {
    throw "未找到 Android Arm64 Release APK 产物"
}

# 1.5 强制发布身份、签名证书指纹、递增 versionCode 与纯净载荷硬门禁（未过物理拒绝覆盖 Release\cloud）
$workspaceRoot = Split-Path -Parent $repoRoot
$identityGuard = Join-Path $workspaceRoot "scripts\release_identity_guard.py"
if (-not (Test-Path -LiteralPath $identityGuard -PathType Leaf)) {
    throw "未找到发布身份校验脚本：$identityGuard"
}
Write-Host "[ReleaseGate] 运行 PureCloud 发布身份与签名门禁校验..."
& python $identityGuard verify-apk --root $workspaceRoot --app cloud --apk $builtApk --require-strictly-greater-than-live
if ($LASTEXITCODE -ne 0) {
    throw "发布门禁拦截：PureCloud APK 未通过包名/签名指纹/递增 versionCode/载荷校验，已中止覆盖 Release\cloud！"
}
& python $identityGuard verify-payload --root $workspaceRoot --app cloud --path $builtExe
if ($LASTEXITCODE -ne 0) {
    throw "发布门禁拦截：PureCloud Windows 产物身份/载荷校验失败，已中止覆盖 Release\cloud！"
}

$exeName = "PureCloud-win64.exe"
$apkName = "PureCloud-android-arm64.apk"

function Get-Sha256Hex {
    param([string]$FilePath)
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $stream = [System.IO.File]::OpenRead($FilePath)
        try {
            $hashBytes = $sha.ComputeHash($stream)
            return ([System.BitConverter]::ToString($hashBytes) -replace "-", "")
        } finally {
            $stream.Dispose()
        }
    } finally {
        $sha.Dispose()
    }
}

# 2. 校验暂存文件与已经通过发布门禁的双端产物 SHA-256 一致
$stagingId = [guid]::NewGuid().ToString("N")
$tmpExe = Join-Path $seriesCloudReleaseDir ".$exeName.$stagingId.staging"
$tmpApk = Join-Path $seriesCloudReleaseDir ".$apkName.$stagingId.staging"
$builtExeHash = Get-Sha256Hex -FilePath $builtExe
$builtApkHash = Get-Sha256Hex -FilePath $builtApk
try {
    Copy-Item -LiteralPath $builtExe -Destination $tmpExe
    Copy-Item -LiteralPath $builtApk -Destination $tmpApk
    if ((Get-Sha256Hex -FilePath $tmpExe) -ne $builtExeHash) {
        throw "Windows 安装包暂存指纹不一致"
    }
    if ((Get-Sha256Hex -FilePath $tmpApk) -ne $builtApkHash) {
        throw "Android 安装包暂存指纹不一致"
    }
} catch {
    Remove-Item -LiteralPath $tmpExe, $tmpApk -Force -ErrorAction SilentlyContinue
    throw
}

# 3. 将 F:\AI_Workspace\Projects\Pure series\Release\cloud 根目录下已有旧版安装包全部移入同路径「旧版」文件夹（同名自动附带原修改时间戳防覆盖）
function Move-ToOldArchive {
    param(
        [System.IO.FileInfo]$FileItem,
        [string]$ArchiveRoot
    )
    $destPath = Join-Path $ArchiveRoot $FileItem.Name
    if (Test-Path $destPath) {
        $stamp = $FileItem.LastWriteTime.ToString("yyyyMMdd_HHmmss")
        $base = [System.IO.Path]::GetFileNameWithoutExtension($FileItem.Name)
        $ext = [System.IO.Path]::GetExtension($FileItem.Name)
        $destPath = Join-Path $ArchiveRoot "${base}_${stamp}${ext}"
        $seq = 2
        while (Test-Path $destPath) {
            $destPath = Join-Path $ArchiveRoot "${base}_${stamp}_${seq}${ext}"
            $seq++
        }
    }
    Move-Item -Path $FileItem.FullName -Destination $destPath -Force
    Write-Host "[OldArchive] 已移入旧版文件夹 -> $(Split-Path -Leaf $destPath)"
}

Get-ChildItem -Path $seriesCloudReleaseDir -File -ErrorAction SilentlyContinue |
    Where-Object {
        $_.Name -match '^(CloudGlass|PureGlass|PureCloud)(?:[-_.].*)?\.(exe|apk)$'
    } |
    ForEach-Object {
        Move-ToOldArchive -FileItem $_ -ArchiveRoot $oldArchiveDir
    }

# 4. 原子就位最新双端无版本号安装包
$seriesExeDest = Join-Path $seriesCloudReleaseDir $exeName
$seriesApkDest = Join-Path $seriesCloudReleaseDir $apkName
Move-Item -Path $tmpExe -Destination $seriesExeDest -Force
Move-Item -Path $tmpApk -Destination $seriesApkDest -Force

# 5. 同步更新项目内便携运行副本（若旧 PureCloud.exe 正在桌面运行被文件锁占用，仅发出提示而不中断主发布）
try {
    Copy-Item -Path $seriesExeDest -Destination (Join-Path $releaseDir "PureCloud.exe") -Force
} catch {
    Write-Warning "[LocalCopy] F:\AI_Workspace\Projects\Pure series\PureCloud\Release\PureCloud.exe 正在运行中无法覆盖，已跳过本地副本更新；最新安装包已就位于 $seriesExeDest"
}
try {
    Copy-Item -Path $seriesApkDest -Destination (Join-Path $releaseDir $apkName) -Force
} catch {
    Write-Warning "[LocalCopy] 无法更新本地 APK 副本 ($apkName)：$($_.Exception.Message)"
}

Write-Host "[SeriesRelease] 已发布最新双端安装包 -> $seriesCloudReleaseDir"

# 6. 可选同步最新 APK 至云盘（离线不阻断本地发布）
if (-not $SkipCloudSync) {
    $syncScript = Join-Path $PSScriptRoot "sync-apk-to-cloud.ps1"
    if (Test-Path $syncScript) {
        & $syncScript -ApkPath $seriesApkDest
    }
}

# 7. 打印最新发布目录与旧版文件夹摘要
Write-Host "`n================ PureCloud 最新安装包 ($seriesCloudReleaseDir) ================"
Get-ChildItem -Path $seriesCloudReleaseDir -File | Sort-Object Name | ForEach-Object {
    $mb = [math]::Round($_.Length / 1MB, 2)
    $sha = (Get-Sha256Hex -FilePath $_.FullName).Substring(0, 16).ToLower()
    Write-Host ("  - {0,-36} {1,7} MB  SHA256:{2}..." -f $_.Name, $mb, $sha)
}
Write-Host "`n---------------- 旧版文件夹 ($oldArchiveDir) ----------------"
$oldFiles = Get-ChildItem -Path $oldArchiveDir -File -ErrorAction SilentlyContinue | Sort-Object LastWriteTime -Descending
if ($oldFiles) {
    $oldFiles | ForEach-Object {
        $mb = [math]::Round($_.Length / 1MB, 2)
        Write-Host ("  - {0,-44} {1,7} MB  {2}" -f $_.Name, $mb, $_.LastWriteTime.ToString("yyyy-MM-dd HH:mm:ss"))
    }
} else {
    Write-Host "  (暂无旧版文件)"
}
