param(
    [switch]$AlsoBuildWindowsTestBinary
)

$ErrorActionPreference = "Stop"
$repoRoot = Split-Path -Parent $PSScriptRoot
foreach ($dir in @($env:GOPATH, $env:GOCACHE, $env:GOMODCACHE, $env:GOTMPDIR)) {
    if ($dir -and -not (Test-Path $dir)) {
        New-Item -ItemType Directory -Force -Path $dir | Out-Null
    }
}

$tsDir = Join-Path $repoRoot "tsbridge"
$outSo = Join-Path $repoRoot "src-tauri\gen\android\app\src\main\jniLibs\arm64-v8a\libtsbridge.so"
$ndkClang = Join-Path $env:NDK_HOME "toolchains\llvm\prebuilt\windows-x86_64\bin\aarch64-linux-android24-clang.cmd"

if (-not (Test-Path $ndkClang)) {
    throw "未找到 Android NDK clang: $ndkClang"
}

Push-Location $tsDir
try {
    Write-Host "[tsbridge] 正在拉取并校验 Go 模块依赖 (tailscale.com/tsnet)..."
    if ($env:GOPROXY -ne "off") {
        & go mod download
        if ($LASTEXITCODE -ne 0) { throw "go mod download failed" }
    }
    & go mod verify
    if ($LASTEXITCODE -ne 0) { throw "go mod verify 失败" }

    Write-Host "[tsbridge] 正在交叉编译 Android arm64-v8a 用户态 Tailscale 引擎 -> $outSo"
    $env:GOOS = "android"
    $env:GOARCH = "arm64"
    $env:CGO_ENABLED = "1"
    $env:CC = $ndkClang
    $env:CGO_LDFLAGS = "-Wl,-z,max-page-size=16384"

    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $outSo) | Out-Null
    $omitTags = "ts_omit_aws,ts_omit_bird,ts_omit_capture,ts_omit_completion,ts_omit_completion_scripts,ts_omit_desktop_sessions,ts_omit_kube,ts_omit_ssh,ts_omit_tap,ts_omit_wakeonlan"
    & go build -mod=readonly -buildvcs=false -trimpath -buildmode=pie -tags $omitTags -ldflags="-s -w" -o $outSo .
    if ($LASTEXITCODE -ne 0) {
        Write-Warning "[tsbridge] 带裁剪 build tags 编译未通过，自动回退标准 Android arm64 PIE 构建..."
        & go build -mod=readonly -buildvcs=false -trimpath -buildmode=pie -ldflags="-s -w" -o $outSo .
        if ($LASTEXITCODE -ne 0) { throw "交叉编译 libtsbridge.so 失败" }
    }

    $llvmStrip = Join-Path $env:NDK_HOME "toolchains\llvm\prebuilt\windows-x86_64\bin\llvm-strip.exe"
    if (Test-Path $llvmStrip) {
        & $llvmStrip --strip-unneeded $outSo
    }

    $soInfo = Get-Item $outSo
    $soMb = [math]::Round($soInfo.Length / 1MB, 2)
    Write-Host "[tsbridge] Android libtsbridge.so 构建成功: $soMb MB ($($soInfo.Length) B)"

    # 校验 ELF 64-bit AArch64 PIE 格式
    python -c "
h = open(r'$outSo', 'rb').read(64)
assert h[:4] == b'\x7fELF', 'Not ELF'
assert h[4] == 2, 'Not 64-bit ELF'
assert int.from_bytes(h[16:18], 'little') == 3, 'Not PIE (ET_DYN)'
assert int.from_bytes(h[18:20], 'little') == 183, 'Not AArch64'
print('[tsbridge] ELF 校验通过: 64-bit AArch64 PIE (Android 7~16 兼容)')
"

    if ($AlsoBuildWindowsTestBinary) {
        $winOut = Join-Path $repoRoot ".cache\tsbridge-test.exe"
        New-Item -ItemType Directory -Force -Path (Split-Path -Parent $winOut) | Out-Null
        $env:GOOS = "windows"
        $env:GOARCH = "amd64"
        $env:CGO_ENABLED = "0"
        Remove-Item Env:\CC -ErrorAction SilentlyContinue
        Remove-Item Env:\CGO_LDFLAGS -ErrorAction SilentlyContinue
        & go build -mod=readonly -buildvcs=false -trimpath -ldflags="-s -w" -o $winOut .
        if ($LASTEXITCODE -ne 0) { throw "编译 Windows 验证二进制失败" }
        Write-Host "[tsbridge] Windows 验证二进制构建成功: $winOut"
    }
} finally {
    Pop-Location
}
