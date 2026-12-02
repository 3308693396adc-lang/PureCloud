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
$builtExe = Join-Path $repoRoot "src-tauri\target\release\cloudglass.exe"
$apkCandidates = @(
    (Join-Path $repoRoot "src-tauri\gen\android\app\build\outputs\apk\arm64\release\app-arm64-release.apk"),
    (Join-Path $repoRoot "src-tauri\gen\android\app\build\outputs\apk\universal\release\app-universal-release.apk")
) | Where-Object { Test-Path $_ } | Sort-Object { (Get-Item $_).LastWriteTime } -Descending
$builtApk = $apkCandidates | Select-Object -First 1

if (-not (Test-Path $builtExe)) {
    throw "未找到 Windows Release 产物: $builtExe"
}
# 防呆校验：确保 Windows 产物已启用 tauri/custom-protocol 内嵌前端 dist 资源
$exeBytes = [System.IO.File]::ReadAllBytes($builtExe)
$exeAscii = [System.Text.Encoding]::ASCII.GetString($exeBytes)
if (-not $exeAscii.Contains("assets/index-")) {
    throw "安全拦截：$builtExe 未检测到内嵌前端资源 (assets/index-)，疑似未使用生产模式构建。请运行 `pnpm tauri build --no-bundle` 重新编译后再归档！"
}
if (-not $builtApk) {
    throw "未找到 Android Arm64 Release APK 产物"
}

# 1.5 强制发布身份、签名证书指纹、递增 versionCode 与纯净载荷硬门禁（未过物理拒绝覆盖 Release\cloud）
$workspaceRoot = Split-Path -Parent $repoRoot
$identityGuard = Join-Path $workspaceRoot "scripts\release_identity_guard.py"
if (Test-Path $identityGuard) {
    Write-Host "[ReleaseGate] 运行 PureCloud 发布身份与签名门禁校验..."
    & python $identityGuard verify-apk --root $workspaceRoot --app cloud --apk $builtApk --require-strictly-greater-than-live
    if ($LASTEXITCODE -ne 0) {
        throw "发布门禁拦截：PureCloud APK 未通过包名/签名指纹/递增 versionCode/载荷校验，已中止覆盖 Release\cloud！"
    }
    & python $identityGuard verify-payload --root $workspaceRoot --app cloud --path $builtExe
    if ($LASTEXITCODE -ne 0) {
        throw "发布门禁拦截：PureCloud Windows 产物身份/载荷校验失败，已中止覆盖 Release\cloud！"
    }
}

$exeName = "PureCloud-win64.exe"
$apkName = "PureCloud-android-arm64.apk"

$builtExeLen = (Get-Item $builtExe).Length
$builtApkLen = (Get-Item $builtApk).Length

# 2. 先将新版拷贝到暂存文件并校验字节数完全一致（零数据丢失保护）
$tmpExe = Join-Path $seriesCloudReleaseDir ".$exeName.staging"
$tmpApk = Join-Path $seriesCloudReleaseDir ".$apkName.staging"
Copy-Item -Path $builtExe -Destination $tmpExe -Force
Copy-Item -Path $builtApk -Destination $tmpApk -Force

if (-not (Test-Path $tmpExe) -or ((Get-Item $tmpExe).Length -ne $builtExeLen)) {
    Remove-Item -Path $tmpExe, $tmpApk -Force -ErrorAction SilentlyContinue
    throw "Windows 安装包拷贝校验失败，已中止替换旧版！"
}
if (-not (Test-Path $tmpApk) -or ((Get-Item $tmpApk).Length -ne $builtApkLen)) {
    Remove-Item -Path $tmpExe, $tmpApk -Force -ErrorAction SilentlyContinue
    throw "Android 安装包拷贝校验失败，已中止替换旧版！"
}

# 3. 将 F:\Pure series\Release\cloud 根目录下已有旧版安装包全部移入同路径「旧版」文件夹（同名自动附带原修改时间戳防覆盖）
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
    Write-Warning "[LocalCopy] F:\Pure series\PureCloud\Release\PureCloud.exe 正在运行中无法覆盖，已跳过本地副本更新；最新安装包已就位于 $seriesExeDest"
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
    $sha = (Get-FileHash -Path $_.FullName -Algorithm SHA256).Hash.Substring(0, 16).ToLower()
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
