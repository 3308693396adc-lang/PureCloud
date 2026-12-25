# 从 OpenList v4.2.9 官方源码裁剪编译 PureCloud 专属精简内核（Windows amd64 + Android arm64 PIE）
# 仅保留 PureCloud 所需的主流云盘/本地/OpenList/WebDAV 驱动与 SQLite + HTTP API 核心，
# 剔除冷门网盘 SDK (AWS/Azure/SMB/FTP/SFTP/IPFS/Rclone)、Bleve/Meilisearch、MySQL/Postgres、离线下载器及内嵌 WebUI。
param(
    [switch]$Deploy,
    [switch]$SkipSmokeTest,
    [switch]$IncludeLinux,
    [switch]$LinuxOnly
)

$ErrorActionPreference = "Stop"
$repoRoot = Split-Path -Parent $PSScriptRoot
. (Join-Path $PSScriptRoot "env.ps1")

$openlistVer = "v4.2.9"
$cacheDir = Join-Path $repoRoot ".cache"
$tarball = Join-Path $cacheDir "openlist-$openlistVer.tar.gz"
$buildDir = Join-Path $cacheDir "openlist-slim-build"
$outDir = Join-Path $cacheDir "openlist-slim-out"

New-Item -ItemType Directory -Force -Path $cacheDir, $outDir | Out-Null

if (-not (Test-Path $tarball)) {
    Write-Host "[OpenList Slim] 正在下载 OpenList $openlistVer 源码包..."
    & curl.exe -fL --retry 3 --connect-timeout 15 "https://github.com/OpenListTeam/OpenList/archive/refs/tags/$openlistVer.tar.gz" -o $tarball
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path $tarball)) {
        throw "下载 OpenList $openlistVer 源码失败"
    }
}

Write-Host "[OpenList Slim] 解压干净源码到 $buildDir ..."
if (Test-Path $buildDir) {
    Remove-Item -Recurse -Force $buildDir
}
New-Item -ItemType Directory -Force -Path $buildDir | Out-Null
& tar -xzf $tarball -C $buildDir --strip-components=1
if ($LASTEXITCODE -ne 0) { throw "解压 OpenList 源码失败" }

# 应用精简补丁（幂等、可审计）
Write-Host "[OpenList Slim] 应用 PureCloud 专属精简裁剪补丁..."
$patchPy = @'
import os, sys, re

root = sys.argv[1]

def write_file(rel, content):
    p = os.path.join(root, rel)
    with open(p, 'w', encoding='utf-8', newline='\n') as f:
        f.write(content)

def read_file(rel):
    p = os.path.join(root, rel)
    with open(p, 'r', encoding='utf-8') as f:
        return f.read()

def rm_file(rel):
    p = os.path.join(root, rel)
    if os.path.exists(p):
        os.remove(p)

# 1. drivers/all.go: 仅保留 PureCloud 所需的主流云盘 + 本地 + OpenList + WebDAV 驱动（21 个）
write_file("drivers/all.go", """package drivers

import (
\t_ "github.com/OpenListTeam/OpenList/v4/drivers/115"
\t_ "github.com/OpenListTeam/OpenList/v4/drivers/115_open"
\t_ "github.com/OpenListTeam/OpenList/v4/drivers/123"
\t_ "github.com/OpenListTeam/OpenList/v4/drivers/123_open"
\t_ "github.com/OpenListTeam/OpenList/v4/drivers/189"
\t_ "github.com/OpenListTeam/OpenList/v4/drivers/189pc"
\t_ "github.com/OpenListTeam/OpenList/v4/drivers/alias"
\t_ "github.com/OpenListTeam/OpenList/v4/drivers/alist_v3"
\t_ "github.com/OpenListTeam/OpenList/v4/drivers/aliyundrive"
\t_ "github.com/OpenListTeam/OpenList/v4/drivers/aliyundrive_open"
\t_ "github.com/OpenListTeam/OpenList/v4/drivers/baidu_netdisk"
\t_ "github.com/OpenListTeam/OpenList/v4/drivers/google_drive"
\t_ "github.com/OpenListTeam/OpenList/v4/drivers/local"
\t_ "github.com/OpenListTeam/OpenList/v4/drivers/onedrive"
\t_ "github.com/OpenListTeam/OpenList/v4/drivers/onedrive_app"
\t_ "github.com/OpenListTeam/OpenList/v4/drivers/openlist"
\t_ "github.com/OpenListTeam/OpenList/v4/drivers/pikpak"
\t_ "github.com/OpenListTeam/OpenList/v4/drivers/quark_open"
\t_ "github.com/OpenListTeam/OpenList/v4/drivers/quark_uc"
\t_ "github.com/OpenListTeam/OpenList/v4/drivers/quark_uc_tv"
\t_ "github.com/OpenListTeam/OpenList/v4/drivers/webdav"
)

func All() {
}
""")

# 2. internal/search/import.go: 保留内置 SQLite 搜索，剔除 Bleve (20MB+) 与 Meilisearch
write_file("internal/search/import.go", """package search

import (
\t_ "github.com/OpenListTeam/OpenList/v4/internal/search/db"
\t_ "github.com/OpenListTeam/OpenList/v4/internal/search/db_non_full_text"
)
""")

# 3. internal/offline_download/all.go 与 tool/add.go: PureCloud 不使用 OpenList 离线下载工具（并断开 thunder*/guangyapan 间接依赖）
write_file("internal/offline_download/all.go", """package offline_download
""")
write_file("internal/offline_download/tool/add.go", """package tool

import (
\t"context"
\t"fmt"

\t"github.com/OpenListTeam/OpenList/v4/internal/driver"
\t"github.com/OpenListTeam/OpenList/v4/internal/task"
)

type DeletePolicy string

const (
\tDeleteOnUploadSucceed DeletePolicy = "delete_on_upload_succeed"
\tDeleteOnUploadFailed  DeletePolicy = "delete_on_upload_failed"
\tDeleteNever           DeletePolicy = "delete_never"
\tDeleteAlways          DeletePolicy = "delete_always"
\tUploadDownloadStream  DeletePolicy = "upload_download_stream"
)

type AddURLArgs struct {
\tURL          string
\tDstDirPath   string
\tTool         string
\tDeletePolicy DeletePolicy
}

func AddURL(ctx context.Context, args *AddURLArgs) (task.TaskExtensionInfo, error) {
\treturn nil, fmt.Errorf("offline download is disabled in PureCloud slim build")
}

func NativeToolName(storage driver.Driver) string {
\treturn ""
}
""")

# 3b. public/dist/index.html: server/static 启动时校验 index.html 存在，写入极简 65 字节占位页替代 10MB WebUI
write_file("public/dist/index.html", "<!doctype html><html><body>PureCloud OpenList Core</body></html>\n")

# 4. internal/archive/all.go: PureCloud 不使用 OpenList 服务端在线解压（剔除 7z/rar/iso9660/mholt）
write_file("internal/archive/all.go", """package archive
""")

# 5. internal/bootstrap/db.go: 仅保留 sqlite3，剔除 MySQL 与 PostgreSQL/pgx 驱动
write_file("internal/bootstrap/db.go", """package bootstrap

import (
\t"fmt"
\tstdlog "log"
\t"strings"
\t"time"

\t"github.com/OpenListTeam/OpenList/v4/cmd/flags"
\t"github.com/OpenListTeam/OpenList/v4/internal/conf"
\t"github.com/OpenListTeam/OpenList/v4/internal/db"
\tlog "github.com/sirupsen/logrus"
\t"gorm.io/gorm"
\t"gorm.io/gorm/logger"
\t"gorm.io/gorm/schema"
)

func InitDB() {
\tlogLevel := logger.Silent
\tif flags.Debug || flags.Dev {
\t\tlogLevel = logger.Info
\t}
\tnewLogger := logger.New(
\t\tstdlog.New(log.StandardLogger().Out, "\\r\\n", stdlog.LstdFlags),
\t\tlogger.Config{
\t\t\tSlowThreshold:             time.Second,
\t\t\tLogLevel:                  logLevel,
\t\t\tIgnoreRecordNotFoundError: true,
\t\t\tColorful:                  true,
\t\t},
\t)
\tgormConfig := &gorm.Config{
\t\tNamingStrategy: schema.NamingStrategy{
\t\t\tTablePrefix: conf.Conf.Database.TablePrefix,
\t\t},
\t\tLogger: newLogger,
\t}
\tvar dB *gorm.DB
\tvar err error
\tif flags.Dev {
\t\tdB, err = gorm.Open(openSQLite("file::memory:?cache=shared"), gormConfig)
\t\tconf.Conf.Database.Type = "sqlite3"
\t} else {
\t\tdatabase := conf.Conf.Database
\t\tswitch database.Type {
\t\tcase "sqlite3":
\t\t\tif !(strings.HasSuffix(database.DBFile, ".db") && len(database.DBFile) > 3) {
\t\t\t\tlog.Fatalf("db name error.")
\t\t\t}
\t\t\tdB, err = gorm.Open(openSQLite(fmt.Sprintf("%s?_journal=WAL&_vacuum=incremental",
\t\t\t\tdatabase.DBFile)), gormConfig)
\t\tdefault:
\t\t\tlog.Fatalf("not supported database type: %s", database.Type)
\t\t}
\t}
\tif err != nil {
\t\tlog.Fatalf("failed to connect database:%s", err.Error())
\t}
\tdb.Init(dB)
}
""")

# 6. internal/net/request.go: 移除 aws-sdk-go/aws/awsutil，改为零依赖结构体深拷贝
req_txt = read_file("internal/net/request.go")
assert '"github.com/aws/aws-sdk-go/aws/awsutil"' in req_txt
req_txt = req_txt.replace('\t"github.com/aws/aws-sdk-go/aws/awsutil"\n', '')
req_txt = req_txt.replace('awsutil.Copy(&finalP, p)', 'finalP = cloneHttpRequestParams(p)')
req_txt = req_txt.replace('awsutil.Copy(&params, d.params)', 'params = cloneHttpRequestParams(d.params)')
req_txt += """
func cloneHttpRequestParams(src *HttpRequestParams) HttpRequestParams {
\tif src == nil {
\t\treturn HttpRequestParams{}
\t}
\tdst := *src
\tif src.HeaderRef != nil {
\t\tdst.HeaderRef = src.HeaderRef.Clone()
\t}
\treturn dst
}
"""
write_file("internal/net/request.go", req_txt)

# 7. internal/net/util.go: 移除 rclone/lib/readers，改为 8 行标准 io.LimitReader 包装
util_txt = read_file("internal/net/util.go")
assert '"github.com/rclone/rclone/lib/readers"' in util_txt
util_txt = util_txt.replace('\t"github.com/rclone/rclone/lib/readers"\n', '')
util_txt = util_txt.replace(
    'return readers.NewLimitedReadCloser(readCloser, length), nil',
    'return &slimLimitedReadCloser{Reader: io.LimitReader(readCloser, length), Closer: readCloser}, nil'
)
util_txt += """
type slimLimitedReadCloser struct {
\tio.Reader
\tio.Closer
}
"""
write_file("internal/net/util.go", util_txt)

# 8. 删除无用的 CLI 交互子命令（彻底断开 bubbletea TUI 与 rclone crypt）
rm_file("cmd/crypt.go")
rm_file("cmd/storage.go")

# 9. internal/bootstrap/run.go: 移除 quic-go(HTTP3)、FTP/SFTP/S3 服务器监听，仅保留 HTTP/HTTPS/Unix
run_txt = """package bootstrap

import (
\t"context"
\t"fmt"
\t"net"
\t"net/http"
\t"os"
\t"strconv"
\t"sync"
\t"time"

\t"github.com/OpenListTeam/OpenList/v4/cmd/flags"
\t"github.com/OpenListTeam/OpenList/v4/internal/bootstrap/data"
\t"github.com/OpenListTeam/OpenList/v4/internal/conf"
\t"github.com/OpenListTeam/OpenList/v4/internal/db"
\t"github.com/OpenListTeam/OpenList/v4/internal/fs"
\t"github.com/OpenListTeam/OpenList/v4/pkg/utils"
\t"github.com/OpenListTeam/OpenList/v4/server"
\t"github.com/OpenListTeam/OpenList/v4/server/middlewares"
\t"github.com/gin-gonic/gin"
\t"github.com/google/uuid"
\t"github.com/pkg/errors"
\tlog "github.com/sirupsen/logrus"
\t"golang.org/x/net/http2"
\t"golang.org/x/net/http2/h2c"
)

func Init() {
\tInitConfig()
\tLog()
\tInitDB()
\tdata.InitData()
\tInitStreamLimit()
\tInitIndex()
\tInitUpgradePatch()
}

func Release() {
\tdb.Close()
}

var (
\trunning      bool
\thttpSrv      *http.Server
\thttpRunning  bool
\thttpsSrv     *http.Server
\thttpsRunning bool
\tunixSrv      *http.Server
\tunixRunning  bool
)

func IsRunning(t string) bool {
\tswitch t {
\tcase "http":
\t\treturn httpRunning
\tcase "https":
\t\treturn httpsRunning
\tcase "unix":
\t\treturn unixRunning
\t}
\treturn running
}

func Start() {
\tif conf.Conf.DelayedStart != 0 {
\t\tutils.Log.Infof("delayed start for %d seconds", conf.Conf.DelayedStart)
\t\ttime.Sleep(time.Duration(conf.Conf.DelayedStart) * time.Second)
\t}
\tInitOfflineDownloadTools()
\tLoadStorages()
\tInitTaskManager()
\tif !flags.Debug && !flags.Dev {
\t\tgin.SetMode(gin.ReleaseMode)
\t}
\tr := gin.New()
\tif conf.Conf.Log.Filter.Enable {
\t\tr.Use(middlewares.FilteredLogger())
\t} else {
\t\tr.Use(gin.LoggerWithWriter(log.StandardLogger().Out))
\t}
\tr.Use(gin.RecoveryWithWriter(log.StandardLogger().Out))

\tserver.Init(r)
\tvar httpHandler http.Handler = r
\tif conf.Conf.Scheme.EnableH2c {
\t\thttpHandler = h2c.NewHandler(r, &http2.Server{})
\t}
\tif conf.Conf.Scheme.HttpPort != -1 {
\t\thttpBase := fmt.Sprintf("%s:%d", conf.Conf.Scheme.Address, conf.Conf.Scheme.HttpPort)
\t\tfmt.Printf("start HTTP server @ %s\\n", httpBase)
\t\tutils.Log.Infof("start HTTP server @ %s", httpBase)
\t\thttpSrv = &http.Server{Addr: httpBase, Handler: httpHandler}
\t\tgo func() {
\t\t\thttpRunning = true
\t\t\terr := httpSrv.ListenAndServe()
\t\t\thttpRunning = false
\t\t\tif err != nil && !errors.Is(err, http.ErrServerClosed) {
\t\t\t\thandleEndpointStartFailedHooks("http", err)
\t\t\t\tutils.Log.Errorf("failed to start http: %s", err.Error())
\t\t\t} else {
\t\t\t\thandleEndpointShutdownHooks("http")
\t\t\t}
\t\t}()
\t}
\tif conf.Conf.Scheme.HttpsPort != -1 {
\t\thttpsBase := fmt.Sprintf("%s:%d", conf.Conf.Scheme.Address, conf.Conf.Scheme.HttpsPort)
\t\tfmt.Printf("start HTTPS server @ %s\\n", httpsBase)
\t\tutils.Log.Infof("start HTTPS server @ %s", httpsBase)
\t\thttpsSrv = &http.Server{Addr: httpsBase, Handler: r}
\t\tgo func() {
\t\t\thttpsRunning = true
\t\t\terr := httpsSrv.ListenAndServeTLS(conf.Conf.Scheme.CertFile, conf.Conf.Scheme.KeyFile)
\t\t\thttpsRunning = false
\t\t\tif err != nil && !errors.Is(err, http.ErrServerClosed) {
\t\t\t\thandleEndpointStartFailedHooks("https", err)
\t\t\t\tutils.Log.Errorf("failed to start https: %s", err.Error())
\t\t\t} else {
\t\t\t\thandleEndpointShutdownHooks("https")
\t\t\t}
\t\t}()
\t}
\tif conf.Conf.Scheme.UnixFile != "" {
\t\tfmt.Printf("start unix server @ %s\\n", conf.Conf.Scheme.UnixFile)
\t\tutils.Log.Infof("start unix server @ %s", conf.Conf.Scheme.UnixFile)
\t\tunixSrv = &http.Server{Handler: httpHandler}
\t\tgo func() {
\t\t\tlistener, err := net.Listen("unix", conf.Conf.Scheme.UnixFile)
\t\t\tif err != nil {
\t\t\t\tutils.Log.Errorf("failed to listen unix: %+v", err)
\t\t\t\treturn
\t\t\t}
\t\t\tunixRunning = true
\t\t\tmode, err := strconv.ParseUint(conf.Conf.Scheme.UnixFilePerm, 8, 32)
\t\t\tif err == nil {
\t\t\t\t_ = os.Chmod(conf.Conf.Scheme.UnixFile, os.FileMode(mode))
\t\t\t}
\t\t\terr = unixSrv.Serve(listener)
\t\t\tunixRunning = false
\t\t\tif err != nil && !errors.Is(err, http.ErrServerClosed) {
\t\t\t\thandleEndpointStartFailedHooks("unix", err)
\t\t\t\tutils.Log.Errorf("failed to start unix: %s", err.Error())
\t\t\t} else {
\t\t\t\thandleEndpointShutdownHooks("unix")
\t\t\t}
\t\t}()
\t}
\trunning = true
}

func Shutdown(timeout time.Duration) {
\tutils.Log.Println("Shutdown server...")
\tfs.ArchiveContentUploadTaskManager.RemoveAll()
\tctx, cancel := context.WithTimeout(context.Background(), timeout)
\tdefer cancel()
\tvar wg sync.WaitGroup
\tif httpSrv != nil && conf.Conf.Scheme.HttpPort != -1 {
\t\twg.Add(1)
\t\tgo func() {
\t\t\tdefer wg.Done()
\t\t\tif err := httpSrv.Shutdown(ctx); err != nil {
\t\t\t\tutils.Log.Error("HTTP server shutdown err: ", err)
\t\t\t}
\t\t\thttpSrv = nil
\t\t}()
\t}
\tif httpsSrv != nil && conf.Conf.Scheme.HttpsPort != -1 {
\t\twg.Add(1)
\t\tgo func() {
\t\t\tdefer wg.Done()
\t\t\tif err := httpsSrv.Shutdown(ctx); err != nil {
\t\t\t\tutils.Log.Error("HTTPS server shutdown err: ", err)
\t\t\t}
\t\t\thttpsSrv = nil
\t\t}()
\t}
\tif unixSrv != nil && conf.Conf.Scheme.UnixFile != "" {
\t\twg.Add(1)
\t\tgo func() {
\t\t\tdefer wg.Done()
\t\t\tif err := unixSrv.Shutdown(ctx); err != nil {
\t\t\t\tutils.Log.Error("Unix server shutdown err: ", err)
\t\t\t}
\t\t\tunixSrv = nil
\t\t}()
\t}
\twg.Wait()
\tutils.Log.Println("Server exit")
\trunning = false
}

type EndpointStartFailedHook func(string, string)
type EndpointShutdownHook func(string)

var (
\tendpointStartFailedHooks map[string]EndpointStartFailedHook
\tendpointShutdownHooks    map[string]EndpointShutdownHook
)

func RegisterEndpointStartFailedHook(hook EndpointStartFailedHook) string {
\tid := uuid.NewString()
\tendpointStartFailedHooks[id] = hook
\treturn id
}

func RemoveEndpointStartFailedHook(id string) {
\tdelete(endpointStartFailedHooks, id)
}

func RegisterEndpointShutdownHook(hook EndpointShutdownHook) string {
\tid := uuid.NewString()
\tendpointShutdownHooks[id] = hook
\treturn id
}

func RemoveEndpointShutdownHook(id string) {
\tdelete(endpointShutdownHooks, id)
}

func handleEndpointStartFailedHooks(t string, err error) {
\tfor _, hook := range endpointStartFailedHooks {
\t\thook(t, err.Error())
\t}
}

func handleEndpointShutdownHooks(t string) {
\tfor _, hook := range endpointShutdownHooks {
\t\thook(t)
\t}
}

func init() {
\tendpointShutdownHooks = make(map[string]EndpointShutdownHook)
\tendpointStartFailedHooks = make(map[string]EndpointStartFailedHook)
}
"""
write_file("internal/bootstrap/run.go", run_txt)

# 10. server/router.go: 移除 S3 / MCP 服务端与 FTP/SFTP/S3 文件，避免拉入 gofakes3 / sftpd / ftpserverlib
router_txt = read_file("server/router.go")
router_txt = router_txt.replace('\tS3(g.Group("/s3"))\n', '')
router_txt = router_txt.replace('\tMCP(g)\n', '')
router_txt = re.sub(r'\nfunc InitS3\(e \*gin\.Engine\) \{[\s\S]*?\n\}\s*$', '\n', router_txt)
write_file("server/router.go", router_txt)
for rel in ("server/s3.go", "server/mcp.go", "server/ftp.go", "server/sftp.go"):
    rm_file(rel)

print("[OpenList Slim] 补丁全部应用成功")
'@

$patchPy | & python - $buildDir
if ($LASTEXITCODE -ne 0) { throw "应用 OpenList 精简补丁失败" }

$builtAt = (Get-Date).ToString("yyyy-MM-dd HH:mm:ss zzz")
$ldflags = "-s -w -X 'github.com/OpenListTeam/OpenList/v4/internal/conf.BuiltAt=$builtAt' -X 'github.com/OpenListTeam/OpenList/v4/internal/conf.GitAuthor=PureCloud Slim Builder' -X 'github.com/OpenListTeam/OpenList/v4/internal/conf.GitCommit=v4.2.9-slim' -X 'github.com/OpenListTeam/OpenList/v4/internal/conf.Version=$openlistVer-slim' -X 'github.com/OpenListTeam/OpenList/v4/internal/conf.WebVersion=none'"

$winOut = Join-Path $outDir "openlist-windows-amd64-slim.exe"
$androidOut = Join-Path $outDir "libopenlist-arm64-slim.so"
$linuxOut = Join-Path $outDir "openlist-linux-amd64-slim"

Push-Location $buildDir
try {
    Write-Host "[OpenList Slim] 配置 Go 模块代理 (goproxy.cn 加速，按需仅拉取裁剪后的可达依赖)..."
    $env:GOTOOLCHAIN = "local"
    $env:GOPROXY = "https://goproxy.cn,https://proxy.golang.org,direct"

    if ($LinuxOnly -or $IncludeLinux) {
        Write-Host "[OpenList Slim] 正在交叉编译 Linux amd64 精简内核 -> $linuxOut"
        $env:GOOS = "linux"
        $env:GOARCH = "amd64"
        $env:CGO_ENABLED = "0"
        Remove-Item Env:\CC -ErrorAction SilentlyContinue
        Remove-Item Env:\CGO_LDFLAGS -ErrorAction SilentlyContinue
        & go build -trimpath -tags "jsoniter" -ldflags="$ldflags" -o $linuxOut .
        if ($LASTEXITCODE -ne 0) { throw "编译 Linux 精简 OpenList 失败" }

        $linSz = (Get-Item $linuxOut).Length
        Write-Host ("[OpenList Slim] Linux 内核构建成功: {0:N2} MB ({1} B)" -f ($linSz / 1MB), $linSz)

        @'
import sys
p = sys.argv[1]
h = open(p, 'rb').read(64)
assert h[:4] == b'\x7fELF', 'Not ELF'
assert h[4] == 2, 'Not 64-bit ELF'
assert int.from_bytes(h[18:20], 'little') == 0x3E, 'Not x86-64'
print("[OpenList Slim] Linux ELF 校验通过 (64-bit x86-64 static Go binary)")
'@ | & python - $linuxOut
        if ($LASTEXITCODE -ne 0) { throw "Linux ELF 校验失败" }
    }

    if (-not $LinuxOnly) {
        # 1. 编译 Windows amd64 精简内核（先用于本机端到端冒烟验证）
        Write-Host "[OpenList Slim] 正在编译 Windows amd64 精简内核 -> $winOut"
        $env:GOOS = "windows"
        $env:GOARCH = "amd64"
        $env:CGO_ENABLED = "0"
        Remove-Item Env:\CC -ErrorAction SilentlyContinue
        Remove-Item Env:\CGO_LDFLAGS -ErrorAction SilentlyContinue
        & go build -trimpath -tags "jsoniter" -ldflags="$ldflags" -o $winOut .
        if ($LASTEXITCODE -ne 0) { throw "编译 Windows 精简 OpenList 失败" }

        $winSz = (Get-Item $winOut).Length
        Write-Host ("[OpenList Slim] Windows 内核构建成功: {0:N2} MB ({1} B)" -f ($winSz / 1MB), $winSz)

        # 2. 交叉编译 Android arm64-v8a 精简内核（使用 NDK 原生 C SQLite + 16KB 页对齐 + PIE）
        $ndkClang = Join-Path $env:NDK_HOME "toolchains\llvm\prebuilt\windows-x86_64\bin\aarch64-linux-android24-clang.cmd"
        $llvmStrip = Join-Path $env:NDK_HOME "toolchains\llvm\prebuilt\windows-x86_64\bin\llvm-strip.exe"
        if (-not (Test-Path $ndkClang)) { throw "未找到 NDK clang: $ndkClang" }

        Write-Host "[OpenList Slim] 正在交叉编译 Android arm64-v8a PIE 精简内核 (sqlite_cgo_compat) -> $androidOut"
        $env:GOOS = "android"
        $env:GOARCH = "arm64"
        $env:CGO_ENABLED = "1"
        $env:CC = $ndkClang
        $env:CGO_LDFLAGS = "-Wl,-z,max-page-size=16384"
        & go build -trimpath -buildmode=pie -tags "jsoniter,sqlite_cgo_compat" -ldflags="$ldflags" -o $androidOut .
        if ($LASTEXITCODE -ne 0) { throw "编译 Android 精简 OpenList 失败" }

        if (Test-Path $llvmStrip) {
            & $llvmStrip --strip-unneeded $androidOut
        }

        $andSz = (Get-Item $androidOut).Length
        Write-Host ("[OpenList Slim] Android 内核构建成功: {0:N2} MB ({1} B)" -f ($andSz / 1MB), $andSz)

        # 校验 Android ELF 64-bit AArch64 PIE 格式与 deflate 压缩体积
        @'
import os, sys, zipfile, io
p = sys.argv[1]
h = open(p, 'rb').read(64)
assert h[:4] == b'\x7fELF', 'Not ELF'
assert h[4] == 2, 'Not 64-bit ELF'
assert int.from_bytes(h[16:18], 'little') == 3, 'Not PIE (ET_DYN)'
assert int.from_bytes(h[18:20], 'little') == 183, 'Not AArch64'
buf = io.BytesIO()
with zipfile.ZipFile(buf, 'w', zipfile.ZIP_DEFLATED, compresslevel=9) as z:
    z.write(p, 'libopenlist.so')
print(f"[OpenList Slim] ELF 校验通过 (64-bit AArch64 PIE): raw={os.path.getsize(p)/1024/1024:.2f} MB, apk-deflate={buf.tell()/1024/1024:.2f} MB")
'@ | & python - $androidOut
        if ($LASTEXITCODE -ne 0) { throw "Android ELF 校验失败" }
    }
} finally {
    Pop-Location
}

# 3. 端到端兼容冒烟测试：拷贝一份现役 data.db 到临时隔离目录，实测启动、登录、驱动状态、目录列举（绝不改动原 data.db）
if ((-not $SkipSmokeTest) -and (-not $LinuxOnly)) {
    Write-Host "[OpenList Slim] 正在执行隔离数据目录端到端冒烟验证..."
    $smokeDir = Join-Path $cacheDir "openlist-slim-smoke"
    if (Test-Path $smokeDir) { Remove-Item -Recurse -Force $smokeDir }
    New-Item -ItemType Directory -Force -Path $smokeDir | Out-Null

    $srcDataDir = Join-Path $repoRoot "Release\data"
    $srcDb = Join-Path $srcDataDir "data.db"
    $srcCfg = Join-Path $srcDataDir "cloudglass_config.json"
    $testPort = 15244

    if (Test-Path $srcDb) {
        Copy-Item $srcDb (Join-Path $smokeDir "data.db") -Force
        foreach ($wal in @("data.db-wal", "data.db-shm")) {
            $wp = Join-Path $srcDataDir $wal
            if (Test-Path $wp) { Copy-Item $wp (Join-Path $smokeDir $wal) -Force }
        }
    }
    $olSmokeCfg = @{
        force = $false
        site_url = ""
        jwt_secret = "purecloud-smoke-test"
        token_expires_in = 48
        database = @{
            type = "sqlite3"
            table_prefix = "x_"
            db_file = (Join-Path $smokeDir "data.db")
        }
        scheme = @{
            address = "127.0.0.1"
            http_port = $testPort
            https_port = -1
        }
        log = @{ enable = $false }
    } | ConvertTo-Json -Depth 6
    [System.IO.File]::WriteAllText(
        (Join-Path $smokeDir "config.json"),
        $olSmokeCfg,
        (New-Object System.Text.UTF8Encoding($false))
    )

    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $winOut
    $psi.Arguments = "server --data `"$smokeDir`""
    $psi.WorkingDirectory = $smokeDir
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $proc = [System.Diagnostics.Process]::Start($psi)

    try {
        $ready = $false
        for ($i = 0; $i -lt 40; $i++) {
            Start-Sleep -Milliseconds 250
            try {
                $r = Invoke-WebRequest -Uri "http://127.0.0.1:$testPort/ping" -UseBasicParsing -TimeoutSec 2
                if ($r.StatusCode -eq 200 -and $r.Content -match "pong") {
                    $ready = $true
                    break
                }
            } catch {}
        }
        if (-not $ready) {
            throw "精简版 OpenList 启动超时（/ping 未响应）"
        }
        Write-Host "[OpenList Slim] /ping 响应 200 OK!"

        if (Test-Path $srcCfg) {
            $cgCfg = Get-Content $srcCfg -Raw -Encoding UTF8 | ConvertFrom-Json
            $pwd = [string]$cgCfg.openlist_admin_password
            if ($pwd) {
                $loginBody = @{ username = "admin"; password = $pwd } | ConvertTo-Json -Compress
                $loginResp = Invoke-RestMethod -Uri "http://127.0.0.1:$testPort/api/auth/login" -Method Post -ContentType "application/json" -Body $loginBody
                if ([int]$loginResp.code -ne 200) { throw "登录失败: $($loginResp.message)" }
                $tok = [string]$loginResp.data.token
                $hdr = @{ Authorization = $tok }

                $drvResp = Invoke-RestMethod -Uri "http://127.0.0.1:$testPort/api/admin/driver/names" -Headers $hdr
                Write-Host ("[OpenList Slim] 已注册驱动数量: {0} ({1})" -f $drvResp.data.Count, ($drvResp.data -join ", "))
                foreach ($must in @("Local", "OpenList", "AliyundriveOpen", "Quark", "GoogleDrive", "BaiduNetdisk", "WebDav")) {
                    if ($drvResp.data -notcontains $must) {
                        throw "缺少必备驱动: $must"
                    }
                }

                $stResp = Invoke-RestMethod -Uri "http://127.0.0.1:$testPort/api/admin/storage/list" -Headers $hdr
                Write-Host ("[OpenList Slim] 现有数据库存储加载数: {0}" -f $stResp.data.total)
                foreach ($st in $stResp.data.content) {
                    Write-Host ("  - {0} [{1}] status={2}" -f $st.mount_path, $st.driver, $st.status)
                    if ($st.status -match "no driver") {
                        throw "存储 $($st.mount_path) 驱动缺失: $($st.status)"
                    }
                }

                $listBody = @{ path = "/local"; refresh = $false } | ConvertTo-Json -Compress
                $listResp = Invoke-RestMethod -Uri "http://127.0.0.1:$testPort/api/fs/list" -Method Post -Headers $hdr -ContentType "application/json" -Body $listBody
                if ([int]$listResp.code -ne 200) { throw "/api/fs/list /local 失败: $($listResp.message)" }
                Write-Host ("[OpenList Slim] /api/fs/list /local 返回 {0} 项 — 端到端冒烟验证 100% 通过！" -f $listResp.data.total)
            }
        }
    } finally {
        if ($proc -and -not $proc.HasExited) {
            $proc.Kill()
            $proc.WaitForExit(3000) | Out-Null
        }
        $proc.Dispose()
        Remove-Item -Recurse -Force $smokeDir -ErrorAction SilentlyContinue
    }
}

if ($Deploy) {
    $winBinDir = Join-Path $repoRoot "src-tauri\binaries"
    $releaseDir = Join-Path $repoRoot "Release"
    $androidPrestageDir = Join-Path $repoRoot "src-tauri\binaries\android\arm64-v8a"
    $androidJniDir = Join-Path $repoRoot "src-tauri\gen\android\app\src\main\jniLibs\arm64-v8a"

    New-Item -ItemType Directory -Force -Path $winBinDir, $releaseDir, $androidPrestageDir, $androidJniDir | Out-Null
    Copy-Item $winOut (Join-Path $winBinDir "openlist.exe") -Force
    Copy-Item $winOut (Join-Path $winBinDir "openlist-x86_64-pc-windows-msvc.exe") -Force
    try {
        Copy-Item $winOut (Join-Path $releaseDir "openlist.exe") -Force
    } catch {
        Write-Warning "[OpenList Slim] Release\openlist.exe 当前正在运行被占用，已跳过覆盖（src-tauri\binaries 已更新）"
    }
    Copy-Item $androidOut (Join-Path $androidPrestageDir "libopenlist.so") -Force
    Copy-Item $androidOut (Join-Path $androidJniDir "libopenlist.so") -Force
    Write-Host "[OpenList Slim] 精简版双端内核已部署至 src-tauri\binaries 与 jniLibs\arm64-v8a\libopenlist.so！"
}
