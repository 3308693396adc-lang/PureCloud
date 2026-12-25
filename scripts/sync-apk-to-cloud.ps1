param(
    [Parameter(Mandatory = $false)]
    [string]$Version,

    [Parameter(Mandatory = $false)]
    [string]$ApkPath,

    [Parameter(Mandatory = $false)]
    [string]$CloudDir = "/gdrive",

    [switch]$ForceOpenList,

    [switch]$Strict
)

$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Net.Http

$repoRoot = Split-Path -Parent $PSScriptRoot
$releaseDir = Join-Path $repoRoot "Release"
$dataDir = Join-Path $releaseDir "data"
$tempDir = Join-Path $repoRoot "data\temp"

$apkName = "PureCloud-android-arm64.apk"

if (-not $ApkPath) {
    $seriesCloudDir = Join-Path (Split-Path -Parent $repoRoot) "Release\cloud"
    $candidates = @(
        (Join-Path $seriesCloudDir $apkName),
        (Join-Path $releaseDir $apkName)
    ) | Where-Object { Test-Path $_ }
    $ApkPath = $candidates | Select-Object -First 1
}

if (-not $ApkPath -or -not (Test-Path $ApkPath)) {
    throw "未找到待上传的 Android APK 安装包: $apkName"
}

$apkFile = Get-Item -Path $ApkPath
$verApkName = $apkFile.Name
$localSize = [int64]$apkFile.Length
$localMb = [math]::Round($localSize / 1MB, 2)
Write-Host "[CloudSync] 准备替换网盘旧版 PureCloud / CloudGlass 安卓安装包 -> $verApkName ($localMb MB, $localSize B)"

# -----------------------------------------------------------------------------
# 渠道 A（优先）：若本地挂载了 Google Drive 桌面盘符，直接秒速同步并清理旧版 APK
# -----------------------------------------------------------------------------
$driveMountSynced = $false
foreach ($cloudDrive in @("G:\我的云端硬盘", "H:\我的云端硬盘", "G:\My Drive", "H:\My Drive")) {
    if (Test-Path $cloudDrive) {
        try {
            $destFile = Join-Path $cloudDrive $verApkName
            if (-not ((Test-Path $destFile) -and ((Get-Item $destFile).Length -eq $localSize))) {
                Copy-Item -Path $ApkPath -Destination $destFile -Force
            }
            if ((Test-Path $destFile) -and ((Get-Item $destFile).Length -eq $localSize)) {
                $oldLocalCloudApks = Get-ChildItem -Path $cloudDrive -File -Filter "*.apk" -ErrorAction SilentlyContinue |
                    Where-Object { ($_.Name -match '^(CloudGlass|PureGlass|PureCloud)(?:[-_.].*)?\.apk$') -and ($_.Name -ne $verApkName) }
                foreach ($old in $oldLocalCloudApks) {
                    Remove-Item -Path $old.FullName -Force -ErrorAction SilentlyContinue
                    Write-Host "[CloudSync] 已清理挂载盘旧版: $($old.FullName)"
                }
                Write-Host "[CloudSync] 挂载云端盘已同步并清理完毕 -> $destFile"
                $driveMountSynced = $true
            }
        } catch {
            Write-Warning "[CloudSync] 挂载盘 $cloudDrive 同步失败: $($_.Exception.Message)"
        }
    }
}

if ($driveMountSynced -and (-not $ForceOpenList) -and ($CloudDir -eq "/gdrive")) {
    Write-Host "[CloudSync] 已通过本地 Google Drive 挂载盘秒速完成同步，跳过重复的 OpenList 远程上传。"
    exit 0
}

# -----------------------------------------------------------------------------
# 渠道 B（兜底 / 显式指定）：通过本地嵌入式 OpenList 直传并替换云盘旧版 APK
# 安全顺序：先上传新版 -> refresh:true 校验精确字节数 -> 校验通过后再删所有旧版 CloudGlass*.apk
# -----------------------------------------------------------------------------
$openlistSynced = $false
$spawnedOpenlistProc = $null

function Test-LocalPortReady {
    param([int]$Port)
    try {
        $tcp = New-Object System.Net.Sockets.TcpClient
        $iar = $tcp.BeginConnect("127.0.0.1", $Port, $null, $null)
        $ok = $iar.AsyncWaitHandle.WaitOne(500, $false)
        if ($ok -and $tcp.Connected) {
            $tcp.EndConnect($iar)
            $tcp.Close()
            return $true
        }
        $tcp.Close()
    } catch {}
    return $false
}

function Invoke-OpenListJson {
    param(
        [System.Net.Http.HttpClient]$Client,
        [string]$BaseUrl,
        [string]$Path,
        [object]$Body = $null,
        [string]$Token = ""
    )
    $method = if ($null -ne $Body) { [System.Net.Http.HttpMethod]::Post } else { [System.Net.Http.HttpMethod]::Get }
    $req = New-Object System.Net.Http.HttpRequestMessage($method, "$BaseUrl$Path")
    if ($Token) {
        $req.Headers.TryAddWithoutValidation("Authorization", $Token) | Out-Null
    }
    if ($null -ne $Body) {
        $json = $Body | ConvertTo-Json -Depth 8 -Compress
        $bytes = [System.Text.Encoding]::UTF8.GetBytes($json)
        $content = New-Object System.Net.Http.ByteArrayContent(,$bytes)
        $content.Headers.ContentType = New-Object System.Net.Http.Headers.MediaTypeHeaderValue("application/json")
        $content.Headers.ContentType.CharSet = "utf-8"
        $req.Content = $content
    }
    $resp = $Client.SendAsync($req).GetAwaiter().GetResult()
    $respText = $resp.Content.ReadAsStringAsync().GetAwaiter().GetResult()
    if (-not $respText) {
        throw "OpenList 接口 $Path 返回空响应 (HTTP $([int]$resp.StatusCode))"
    }
    return ($respText | ConvertFrom-Json)
}

function Encode-OpenListPath {
    param([string]$CloudPath)
    $clean = $CloudPath.Trim().Trim("/")
    if (-not $clean) { return "/" }
    $encodedSegs = ($clean -split "/") | Where-Object { $_ -ne "" } | ForEach-Object { [System.Uri]::EscapeDataString($_) }
    return "/" + ($encodedSegs -join "/")
}

try {
    $cfgPath = Join-Path $dataDir "cloudglass_config.json"
    $olCfgPath = Join-Path $dataDir "config.json"
    $openlistExe = Join-Path $releaseDir "openlist.exe"

    if (-not (Test-Path $cfgPath)) {
        throw "未找到配置文件 $cfgPath，跳过 OpenList 网盘同步"
    }

    $cgCfg = Get-Content $cfgPath -Raw -Encoding UTF8 | ConvertFrom-Json
    $adminPwd = [string]$cgCfg.openlist_admin_password
    if (-not $adminPwd) {
        throw "cloudglass_config.json 缺少 openlist_admin_password，无法鉴权 OpenList"
    }

    $port = 5244
    if (Test-Path $olCfgPath) {
        try {
            $olCfg = Get-Content $olCfgPath -Raw -Encoding UTF8 | ConvertFrom-Json
            if ($olCfg.scheme -and $olCfg.scheme.http_port) {
                $port = [int]$olCfg.scheme.http_port
            }
        } catch {}
    }

    if (-not (Test-LocalPortReady -Port $port)) {
        if (-not (Test-Path $openlistExe)) {
            throw "OpenList 未运行且未找到 $openlistExe"
        }
        $dbFile = Join-Path $dataDir "data.db"
        if (-not (Test-Path $dbFile) -or ((Get-Item $dbFile).Length -lt 4096)) {
            throw "安全拦截：$dbFile 缺失或未初始化，禁止 sync-apk-to-cloud 临时拉起 OpenList 覆写空库"
        }
        $existingOl = Get-CimInstance Win32_Process -Filter "Name = 'openlist.exe'" -ErrorAction SilentlyContinue |
            Where-Object { $_.CommandLine -and ($_.CommandLine -like "*$dataDir*") } |
            Select-Object -First 1
        if ($existingOl) {
            throw "安全拦截：检测到指向 $dataDir 的 openlist.exe (PID=$($existingOl.ProcessId)) 已在运行但端口 $port 暂不可达，放弃重复拉起以防 SQLite 损坏"
        }
        $backupDir = Join-Path $dataDir "db_backups"
        New-Item -ItemType Directory -Force -Path $backupDir | Out-Null
        try {
            Copy-Item -Path $dbFile -Destination (Join-Path $backupDir "data.db.presync") -Force -ErrorAction SilentlyContinue
        } catch {}
        Write-Host "[CloudSync] 本地 OpenList (127.0.0.1:$port) 未运行，临时拉起执行云盘替换..."
        New-Item -ItemType Directory -Force -Path $tempDir | Out-Null
        $psi = New-Object System.Diagnostics.ProcessStartInfo
        $psi.FileName = $openlistExe
        $psi.Arguments = "server --data `"$dataDir`""
        $psi.WorkingDirectory = $releaseDir
        $psi.UseShellExecute = $false
        $psi.CreateNoWindow = $true
        $psi.EnvironmentVariables["TEMP"] = $tempDir
        $psi.EnvironmentVariables["TMP"] = $tempDir
        $psi.EnvironmentVariables["TMPDIR"] = $tempDir
        $psi.EnvironmentVariables["NO_PROXY"] = "localhost,127.0.0.1,.aliyundrive.com,.alipan.com,.quark.cn,.uc.cn"

        # 读取 Windows 系统代理或 CloudGlass 手动代理以访问 Google Drive
        $proxyVal = ""
        if ($cgCfg.manual_proxy) {
            $proxyVal = [string]$cgCfg.manual_proxy
        } else {
            try {
                $reg = Get-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Internet Settings" -ErrorAction SilentlyContinue
                if ($reg -and $reg.ProxyEnable -eq 1 -and $reg.ProxyServer) {
                    $proxyVal = $reg.ProxyServer.ToString().Trim()
                }
            } catch {}
        }
        if ($proxyVal) {
            if ($proxyVal -notmatch "^https?://") { $proxyVal = "http://$proxyVal" }
            $psi.EnvironmentVariables["HTTP_PROXY"] = $proxyVal
            $psi.EnvironmentVariables["HTTPS_PROXY"] = $proxyVal
        }

        $spawnedOpenlistProc = [System.Diagnostics.Process]::Start($psi)
        $ready = $false
        for ($i = 0; $i -lt 40; $i++) {
            Start-Sleep -Milliseconds 300
            if (Test-LocalPortReady -Port $port) {
                $ready = $true
                break
            }
        }
        if (-not $ready) {
            throw "临时启动 OpenList 超时（端口 $port 未就绪）"
        }
    }

    $baseUrl = "http://127.0.0.1:$port"
    $handler = New-Object System.Net.Http.HttpClientHandler
    $handler.UseProxy = $false
    $http = New-Object System.Net.Http.HttpClient($handler)
    $http.Timeout = [TimeSpan]::FromMinutes(15)

    try {
        # 1. 登录 OpenList（绝不在日志打印密码或 Token）
        $loginResp = Invoke-OpenListJson -Client $http -BaseUrl $baseUrl -Path "/api/auth/login" -Body @{
            username = "admin"
            password = $adminPwd
        }
        if ([int]$loginResp.code -ne 200 -or -not $loginResp.data -or -not $loginResp.data.token) {
            throw "登录本地 OpenList 失败: $($loginResp.message)"
        }
        $token = [string]$loginResp.data.token

        # 2. 强制刷新读取目标云盘目录，找出旧版 CloudGlass APK
        $cleanDir = "/" + $CloudDir.Trim().Trim("/")
        $beforeList = Invoke-OpenListJson -Client $http -BaseUrl $baseUrl -Path "/api/fs/list" -Token $token -Body @{
            path    = $cleanDir
            refresh = $true
        }
        if ([int]$beforeList.code -ne 200) {
            throw "无法读取云端目录 $cleanDir (code=$($beforeList.code)): $($beforeList.message)（若为 Google Drive 请确认 VPN 已开启）"
        }

        $beforeItems = @()
        if ($beforeList.data -and $beforeList.data.content) {
            $beforeItems = @($beforeList.data.content)
        }

        $existingSame = $beforeItems | Where-Object { (-not $_.is_dir) -and ($_.name -eq $verApkName) } | Select-Object -First 1
        $needUpload = $true
        if ($existingSame -and ([int64]$existingSame.size -eq $localSize)) {
            Write-Host "[CloudSync] 云端 $cleanDir 已存在相同大小安装包 $verApkName ($localSize B)，跳过重复上传"
            $needUpload = $false
        } elseif ($existingSame) {
            Write-Host "[CloudSync] 检测到云端已有旧版同名安装包 $verApkName，先清理再上传新版..."
            $null = Invoke-OpenListJson -Client $http -BaseUrl $baseUrl -Path "/api/fs/remove" -Token $token -Body @{
                dir   = $cleanDir
                names = @($verApkName)
            }
        }

        # 3. 安全顺序第一步：先上传新版 APK 至云端
        if ($needUpload) {
            $destCloudPath = "$cleanDir/$verApkName"
            $encodedDest = Encode-OpenListPath -CloudPath $destCloudPath
            Write-Host "[CloudSync] 正在流式上传 $verApkName -> $destCloudPath ..."

            $fs = [System.IO.File]::OpenRead($ApkPath)
            try {
                $putReq = New-Object System.Net.Http.HttpRequestMessage([System.Net.Http.HttpMethod]::Put, "$baseUrl/api/fs/put")
                $putReq.Headers.TryAddWithoutValidation("Authorization", $token) | Out-Null
                $putReq.Headers.TryAddWithoutValidation("File-Path", $encodedDest) | Out-Null
                $putReq.Headers.TryAddWithoutValidation("As-Task", "false") | Out-Null

                $streamContent = New-Object System.Net.Http.StreamContent($fs, 524288)
                $streamContent.Headers.ContentType = New-Object System.Net.Http.Headers.MediaTypeHeaderValue("application/octet-stream")
                $streamContent.Headers.ContentLength = $localSize
                $putReq.Content = $streamContent

                $putResp = $http.SendAsync($putReq).GetAwaiter().GetResult()
                $putBodyText = $putResp.Content.ReadAsStringAsync().GetAwaiter().GetResult()
                $putJson = $putBodyText | ConvertFrom-Json
                if ([int]$putJson.code -ne 200) {
                    throw "上传新版 APK 失败 (code=$($putJson.code)): $($putJson.message)"
                }
            } finally {
                $fs.Dispose()
            }
            Write-Host "[CloudSync] 上传完成，正在强制刷新校验云端文件字节数..."
        }

        # 4. 安全顺序第二步：强制 refresh:true 校验新版 APK 已真实落盘且字节数 100% 匹配
        $verified = $false
        $afterItems = @()
        for ($attempt = 1; $attempt -le 2; $attempt++) {
            $afterList = Invoke-OpenListJson -Client $http -BaseUrl $baseUrl -Path "/api/fs/list" -Token $token -Body @{
                path    = $cleanDir
                refresh = $true
            }
            if ([int]$afterList.code -ne 200) {
                throw "上传后刷新校验目录 $cleanDir 失败: $($afterList.message)"
            }
            $afterItems = @()
            if ($afterList.data -and $afterList.data.content) {
                $afterItems = @($afterList.data.content)
            }
            $newRemote = $afterItems | Where-Object { (-not $_.is_dir) -and ($_.name -eq $verApkName) -and ([int64]$_.size -eq $localSize) } | Select-Object -First 1
            if ($newRemote) {
                $verified = $true
                break
            }
            if ($attempt -eq 1) {
                Start-Sleep -Seconds 2
            }
        }

        if (-not $verified) {
            throw "安全拦截：未能在 $cleanDir 校验到字节数完全匹配 ($localSize B) 的新版 $verApkName，已取消删除旧版安装包！"
        }
        Write-Host "[CloudSync] 新版云端校验通过: $cleanDir/$verApkName ($localSize B)"

        # 5. 安全顺序第三步：校验通过后删除该目录所有旧版 PureCloud*.apk / CloudGlass*.apk（严禁误删其他应用 APK）
        $oldNames = @(
            $afterItems |
                Where-Object {
                    (-not $_.is_dir) -and
                    ($_.name -match '^(CloudGlass|PureGlass|PureCloud)(?:[-_.].*)?\.apk$') -and
                    ($_.name -ne $verApkName)
                } |
                Select-Object -ExpandProperty name -Unique
        )

        if ($oldNames.Count -gt 0) {
            Write-Host "[CloudSync] 正在清理云端旧版安装包: $($oldNames -join ', ')"
            $rmResp = Invoke-OpenListJson -Client $http -BaseUrl $baseUrl -Path "/api/fs/remove" -Token $token -Body @{
                dir   = $cleanDir
                names = $oldNames
            }
            if ([int]$rmResp.code -ne 200) {
                throw "删除云端旧版安装包失败 (code=$($rmResp.code)): $($rmResp.message)"
            }
            Write-Host "[CloudSync] 已清理 $($oldNames.Count) 个旧版安卓安装包"
        } else {
            Write-Host "[CloudSync] 云端 $cleanDir 无其他旧版安装包需要清理"
        }

        # 6. 最终强制刷新确认
        $finalList = Invoke-OpenListJson -Client $http -BaseUrl $baseUrl -Path "/api/fs/list" -Token $token -Body @{
            path    = $cleanDir
            refresh = $true
        }
        $finalCloudGlass = @()
        if ($finalList.data -and $finalList.data.content) {
            $finalCloudGlass = @(
                $finalList.data.content |
                    Where-Object { (-not $_.is_dir) -and ($_.name -match '^(CloudGlass|PureGlass|PureCloud).*\.apk$') } |
                    ForEach-Object { "$($_.name) ($($_.size) B)" }
            )
        }
        Write-Host "[CloudSync] 云端 $cleanDir 最终保留的 PureCloud 安装包: $($finalCloudGlass -join '; ')"
        $openlistSynced = $true
    } finally {
        $http.Dispose()
        $handler.Dispose()
    }
} catch {
    $errMsg = $_.Exception.Message
    if ($Strict) {
        throw "[CloudSync] OpenList 网盘替换失败: $errMsg"
    } else {
        Write-Warning "[CloudSync] OpenList 网盘 ($CloudDir) 自动替换未完成（不影响本地归档）: $errMsg"
    }
} finally {
    if ($null -ne $spawnedOpenlistProc) {
        try {
            if (-not $spawnedOpenlistProc.HasExited) {
                $spawnedOpenlistProc.Kill()
                $spawnedOpenlistProc.WaitForExit(3000) | Out-Null
            }
            $spawnedOpenlistProc.Dispose()
        } catch {}
    }
}

if ($openlistSynced) {
    Write-Host "[CloudSync] 网盘旧版安卓安装包替换任务全部完成！"
}
