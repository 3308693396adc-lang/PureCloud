package com.cloudglass.app

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.database.sqlite.SQLiteDatabase
import android.net.ConnectivityManager
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.util.Log
import androidx.core.app.NotificationCompat
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.net.HttpURLConnection
import java.net.InetSocketAddress
import java.net.Proxy
import java.net.Socket
import java.net.URL
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Pure Cloud Android 内嵌 OpenList 前台守护与跨盘流式传输保活服务
 * - 严格使用应用私有目录 `filesDir/openlist` 存储数据库与临时缓冲
 * - 通过 ProcessBuilder 拉起 `nativeLibraryDir/libopenlist.so`
 * - 启动前对 SQLite 执行无 VPN 自适应保护：未开启 VPN 时自动将 Google Drive 转入待机保护，保障阿里云盘与夸克网盘 0 秒直连满速可用
 */
class OpenListForegroundService : Service() {

    companion object {
        private const val TAG = "PureCloudOpenListSvc"
        private const val CHANNEL_ID = "purecloud_openlist_daemon"
        private const val NOTIFICATION_ID = 5244
        private const val STANDBY_FILENAME = "gdrive_vpn_standby.json"
        private const val ANDROID_PROXY_MARKER = "android_system_proxy.txt"
        const val ACTION_START = "com.cloudglass.app.action.START_OPENLIST"
        const val ACTION_STOP = "com.cloudglass.app.action.STOP_OPENLIST"
        const val ACTION_KEEP_ALIVE_OAUTH = "com.cloudglass.app.action.KEEP_ALIVE_OAUTH"


        private const val WP00A_EXTRA = "com.cloudglass.app.WP00A_SANDBOX"

        internal fun wp00aRequested(intent: Intent?, environment: Map<String, String> = System.getenv()): Boolean =
            intent?.hasExtra(WP00A_EXTRA) == true ||
                environment.any { (key, value) ->
                    val name = key.uppercase(java.util.Locale.ROOT)
                    (name == "PURECLOUD_SANDBOX_MODE" && value != "0") ||
                        (name != "PURECLOUD_SANDBOX_MODE" && name.startsWith("PURECLOUD_SANDBOX_")) ||
                        name == "PURECLOUD_SINGLE_INSTANCE_PORT"
                }

        private const val DOMESTIC_NO_PROXY =
            "100.64.0.0/10,192.168.0.0/16,172.16.0.0/12,10.0.0.0/8,169.254.0.0/16,localhost,127.0.0.1,::1,.ts.net,.local,.aliyundrive.com,.alipan.com,.aliyundrive.cloud,.aliyundrive.net,.aliyuncs.com,.alicloudccp.com,.quark.cn,.uc.cn,.myqcloud.com,.baidu.com,.bdimg.com,.baidupcs.com,.pcs.baidu.com,.bcebos.com,.123pan.com,.123pan.cn,.115.com,.189.cn,.ctyunapi.cn,.bilibili.com,.bilivideo.com,.hdslb.com,.b23.tv,.douyin.com,.iesdouyin.com,.douyinvod.com,.douyincdn.com,.byteimg.com,.amemv.com,.snssdk.com,.zjcdn.com,.xhscdn.com"
    }

    @Volatile
    private var openlistProcess: Process? = null
    private val running = AtomicBoolean(false)
    private var watchdogThread: Thread? = null
    private var oauthWakeLock: PowerManager.WakeLock? = null
    @Volatile
    private var emptyProxyGlitchCount: Int = 0
    @Volatile
    private var appliedProxyUrl: String? = null
    @Volatile
    private var proxyChangeConfirmCount: Int = 0

    @androidx.annotation.Keep
    private external fun nativePrepareOpenListDb(dataDir: String): Boolean

    private var regularLifecycleStarted = false

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (wp00aRequested(intent)) {
            if (!regularLifecycleStarted) stopSelf(startId)
            return START_NOT_STICKY
        }
        regularLifecycleStarted = true
        if (intent?.action == ACTION_STOP) {
            stopOpenListCleanly()
            stopForeground(STOP_FOREGROUND_REMOVE)
            stopSelf()
            return START_NOT_STICKY
        }

        ensureNotificationChannel()
        YoutubeChallengeSolverServer.ensureStarted(applicationContext, File(filesDir, "openlist"))
        val statusMsg = if (intent?.action == ACTION_KEEP_ALIVE_OAUTH) {
            acquireTemporaryOAuthWakeLock()
            "正在等待浏览器授权返回..."
        } else {
            "后台传输服务运行中"
        }
        val notification = buildForegroundNotification(statusMsg)
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                startForeground(
                    NOTIFICATION_ID,
                    notification,
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC
                )
            } else {
                startForeground(NOTIFICATION_ID, notification)
            }
        } catch (e: Throwable) {
            Log.w(TAG, "切换前台通知受限，退回普通后台服务保活: ${e.message}")
        }

        if (running.compareAndSet(false, true)) {
            startWatchdogAndSpawn()
        }

        return START_STICKY
    }

    override fun onDestroy() {
        if (regularLifecycleStarted) stopOpenListCleanly()
        super.onDestroy()
    }

    override fun onTaskRemoved(rootIntent: Intent?) {
        if (!regularLifecycleStarted || wp00aRequested(rootIntent)) {
            super.onTaskRemoved(rootIntent)
            return
        }
        val keepAlive = runCatching {
            val marker = File(File(filesDir, "openlist"), "keep_alive_bg.txt")
            if (!marker.exists()) true else marker.readText().trim() != "0"
        }.getOrDefault(true)

        if (!keepAlive) {
            stopOpenListCleanly()
            stopForeground(STOP_FOREGROUND_REMOVE)
            stopSelf()
        }
        super.onTaskRemoved(rootIntent)
    }

    override fun onBind(intent: Intent?): IBinder? = null

    private fun startWatchdogAndSpawn() {
        watchdogThread = Thread({
            while (running.get()) {
                try {
                    val proc = openlistProcess
                    if (proc == null || !isProcessAliveCompat(proc)) {
                        proxyChangeConfirmCount = 0
                        spawnOpenListProcess()
                    } else {
                        // 实时刷新系统代理与原生 VPN TUN 标记文件供 Rust 侧零延迟读取（同步双写 filesDir 与 dataDir）
                        val dataDir = File(filesDir, "openlist")
                        val detectedProxy = detectAliveSystemHttpProxy()
                        for (sharedDir in YoutubeChallengeSolverServer.resolveSharedOpenListDirs(applicationContext, dataDir)) {
                            AndroidVpnState.refresh(this, sharedDir)
                            syncAndroidProxyMarker(sharedDir, detectedProxy)
                        }
                        // 若系统 HTTP 代理地址稳定变更（连续 2 轮确认），热重启 OpenList 使 GoogleDrive 立即使用新代理出口
                        val proxyChanged = (detectedProxy ?: "") != (appliedProxyUrl ?: "")
                        if (proxyChanged && oauthWakeLock?.isHeld != true) {
                            proxyChangeConfirmCount += 1
                            if (proxyChangeConfirmCount >= 2) {
                                proxyChangeConfirmCount = 0
                                Log.i(TAG, "检测到系统 HTTP 代理稳定切换 (${appliedProxyUrl ?: "DIRECT"} -> ${detectedProxy ?: "DIRECT"})，正在热重载 OpenList")
                                restartOpenListSubprocessOnly()
                            }
                        } else {
                            proxyChangeConfirmCount = 0
                        }
                    }
                    Thread.sleep(4000L)
                } catch (_: InterruptedException) {
                    break
                } catch (t: Throwable) {
                    Log.e(TAG, "OpenList 守护循环异常: ${t.message}", t)
                    try {
                        Thread.sleep(5000L)
                    } catch (_: InterruptedException) {
                        break
                    }
                }
            }
        }, "purecloud-openlist-watchdog").apply {
            isDaemon = true
            start()
        }
    }

    private fun spawnOpenListProcess() {
        val nativeDir = applicationInfo.nativeLibraryDir
        val binFile = File(nativeDir, "libopenlist.so")
        if (!binFile.exists()) {
            Log.e(TAG, "未找到原生内核文件: ${binFile.absolutePath}")
            return
        }
        runCatching { binFile.setExecutable(true, false) }

        // 严格限定在应用私有目录 filesDir/openlist
        val dataDir = File(filesDir, "openlist")
        val tempDir = File(dataDir, "temp")
        val bleveDir = File(dataDir, "bleve")
        if (!dataDir.exists()) dataDir.mkdirs()
        if (!tempDir.exists()) tempDir.mkdirs()

        // 写入二进制绝对路径标记文件，供 Rust 侧 AppPaths 协同调用（同步双写 filesDir 与 dataDir）
        try {
            val sharedDirs = YoutubeChallengeSolverServer.resolveSharedOpenListDirs(applicationContext, dataDir)
            val tsBin = File(nativeDir, "libtsbridge.so")
            if (tsBin.exists()) {
                runCatching { tsBin.setExecutable(true, false) }
            }
            for (sharedDir in sharedDirs) {
                if (!sharedDir.exists()) sharedDir.mkdirs()
                File(sharedDir, "native_bin_path.txt").writeText(binFile.absolutePath)
                if (tsBin.exists()) {
                    File(sharedDir, "native_tsbridge_path.txt").writeText(tsBin.absolutePath)
                }
            }
        } catch (e: Exception) {
            Log.w(TAG, "写入 native_bin_path.txt 失败: ${e.message}")
        }

        // 确保 config.json 绑定本地回环 127.0.0.1:5244 与私有 temp 目录
        prepareOpenListConfig(dataDir, tempDir, bleveDir)

        val vpnActive = AndroidVpnState.refresh(this, dataDir)
        val detectedProxy = detectAliveSystemHttpProxy()
        for (sharedDir in YoutubeChallengeSolverServer.resolveSharedOpenListDirs(applicationContext, dataDir)) {
            AndroidVpnState.refresh(this, sharedDir)
            syncAndroidProxyMarker(sharedDir, detectedProxy)
        }

        // 若本地 5244 已有存活实例响应，则无需重复拉起
        if (isLocalPortResponding(5244)) {
            Log.i(TAG, "检测到 127.0.0.1:5244 已就绪")
            return
        }

        val databaseReady = runCatching {
            System.loadLibrary("purecloud_lib")
            nativePrepareOpenListDb(dataDir.absolutePath)
        }.getOrElse {
            Log.e(TAG, "无法执行挂载数据库启动检查", it)
            false
        }
        if (!databaseReady) return

        // 关键保护：拉起 OpenList 前检查 VPN/Google 可达性，仅在确实未开启 VPN 时将 GoogleDrive 转入待机保护，
        // 避免 OpenList 在 LoadStorages 阶段连接 googleapis.com 超时卡死 30~60 秒阻塞阿里云盘与夸克网盘
        guardSqliteGoogleDriveBeforeSpawn(dataDir, detectedProxy, vpnActive)

        val pb = ProcessBuilder(
            binFile.absolutePath,
            "server",
            "--data",
            dataDir.absolutePath
        ).directory(dataDir)
            .redirectErrorStream(true)

        val env = pb.environment()
        if (!detectedProxy.isNullOrBlank()) {
            env["HTTP_PROXY"] = detectedProxy
            env["HTTPS_PROXY"] = detectedProxy
            env["http_proxy"] = detectedProxy
            env["https_proxy"] = detectedProxy
        } else {
            env.remove("HTTP_PROXY")
            env.remove("HTTPS_PROXY")
            env.remove("http_proxy")
            env.remove("https_proxy")
        }
        // 强制阿里云盘与夸克网盘直连，不走代理
        env["NO_PROXY"] = DOMESTIC_NO_PROXY
        env["no_proxy"] = DOMESTIC_NO_PROXY

        Log.i(TAG, "正在启动 Android OpenList 内核: ${binFile.absolutePath}, proxy=${detectedProxy ?: "DIRECT/TUN"}")
        val proc = pb.start()
        appliedProxyUrl = detectedProxy
        openlistProcess = proc

        // 异步排空标准输出防止管道阻塞
        Thread({
            try {
                proc.inputStream.bufferedReader().useLines { lines ->
                    lines.forEach { line ->
                        Log.d(TAG, "[openlist] $line")
                    }
                }
            } catch (_: Exception) {
            }
        }, "openlist-stdout-drain").apply {
            isDaemon = true
            start()
        }
    }

    private fun guardSqliteGoogleDriveBeforeSpawn(dataDir: File, proxyUrl: String?, vpnActive: Boolean) {
        val dbFile = File(dataDir, "data.db")
        if (!dbFile.exists()) return

        // /computer 采用按需懒连接策略：拉起服务前先置为待机态，避免远程电脑关机时阻塞启动或首页目录加载
        var computerDb: SQLiteDatabase? = null
        try {
            computerDb = SQLiteDatabase.openDatabase(
                dbFile.absolutePath,
                null,
                SQLiteDatabase.OPEN_READWRITE
            )
            computerDb.execSQL(
                "UPDATE x_storages SET disabled = 1, status = '懒加载待机 · 点击连接电脑' WHERE disabled = 0 AND LOWER(mount_path) = '/computer'"
            )
        } catch (_: Throwable) {
        } finally {
            runCatching { computerDb?.close() }
        }

        val standbyFile = File(dataDir, STANDBY_FILENAME)
        val existingStandby = readStandbyMounts(standbyFile)

        var hasGoogleStorage = existingStandby.isNotEmpty()
        if (!hasGoogleStorage) {
            var roDb: SQLiteDatabase? = null
            try {
                roDb = SQLiteDatabase.openDatabase(
                    dbFile.absolutePath,
                    null,
                    SQLiteDatabase.OPEN_READONLY
                )
                roDb.rawQuery(
                    "SELECT COUNT(1) FROM x_storages WHERE LOWER(driver) LIKE '%google%' OR LOWER(mount_path) LIKE '/gdrive%'",
                    null
                ).use { cursor ->
                    if (cursor.moveToFirst() && cursor.getInt(0) > 0) {
                        hasGoogleStorage = true
                    }
                }
            } catch (_: Throwable) {
                return
            } finally {
                runCatching { roDb?.close() }
            }
        }

        if (!hasGoogleStorage) return

        // 若系统状态栏 VPN (TRANSPORT_VPN) 已激活或已检测到存活本地代理，说明用户明确开启了梯子：
        // 直接认定 Google Drive 应处于启用态，绝不因 5G 蜂窝网络瞬时握手超过 950ms 而误把 /gdrive 关进待机黑屋
        val googleShouldEnable = vpnActive || !proxyUrl.isNullOrBlank() || isGoogleApiReachableQuick(proxyUrl, false)
        var rwDb: SQLiteDatabase? = null
        try {
            rwDb = SQLiteDatabase.openDatabase(
                dbFile.absolutePath,
                null,
                SQLiteDatabase.OPEN_READWRITE
            )
            if (!googleShouldEnable) {
                val newlyPaused = mutableListOf<String>()
                rwDb.rawQuery(
                    "SELECT mount_path FROM x_storages WHERE disabled = 0 AND (LOWER(driver) LIKE '%google%' OR LOWER(mount_path) LIKE '/gdrive%')",
                    null
                ).use { cursor ->
                    while (cursor.moveToNext()) {
                        cursor.getString(0)?.trim()?.takeIf { it.isNotEmpty() }?.let {
                            newlyPaused.add(it)
                        }
                    }
                }
                if (newlyPaused.isNotEmpty()) {
                    val merged = (existingStandby + newlyPaused).distinctBy { it.lowercase() }
                    writeStandbyMounts(standbyFile, merged)
                    rwDb.execSQL(
                        "UPDATE x_storages SET disabled = 1, status = '未开启 VPN · 待机保护中' WHERE disabled = 0 AND (LOWER(driver) LIKE '%google%' OR LOWER(mount_path) LIKE '/gdrive%')"
                    )
                    Log.i(TAG, "未检测到 VPN，已将 Google Drive 转入无损待机保护以确保国内网盘秒开: $merged")
                }
            } else if (existingStandby.isNotEmpty()) {
                for (mp in existingStandby) {
                    rwDb.execSQL(
                        "UPDATE x_storages SET disabled = 0, status = 'work' WHERE LOWER(mount_path) = LOWER(?) AND disabled = 1",
                        arrayOf(mp)
                    )
                }
                writeStandbyMounts(standbyFile, emptyList())
                Log.i(TAG, "检测到 VPN 已连通，已自动恢复待机中的 Google Drive: $existingStandby")
            }
        } catch (e: Throwable) {
            Log.w(TAG, "预处理 SQLite GoogleDrive 待机状态异常: ${e.message}")
        } finally {
            runCatching { rwDb?.close() }
        }
    }

    private fun readStandbyMounts(file: File): List<String> {
        if (!file.exists()) return emptyList()
        return try {
            val obj = JSONObject(file.readText())
            val arr = obj.optJSONArray("standby_mounts") ?: return emptyList()
            val out = mutableListOf<String>()
            for (i in 0 until arr.length()) {
                val s = arr.optString(i, "").trim()
                if (s.isNotEmpty()) out.add(s)
            }
            out
        } catch (_: Throwable) {
            emptyList()
        }
    }

    private fun writeStandbyMounts(file: File, mounts: List<String>) {
        try {
            if (mounts.isEmpty()) {
                if (file.exists()) file.delete()
                return
            }
            val arr = JSONArray()
            mounts.forEach { arr.put(it) }
            val obj = JSONObject().apply {
                put("standby_mounts", arr)
            }
            file.writeText(obj.toString(2))
        } catch (_: Throwable) {
        }
    }

    private fun isGoogleApiReachableQuick(proxyUrl: String?, vpnActive: Boolean): Boolean {
        val hasProxy = !proxyUrl.isNullOrBlank()
        val hasAnyVpn = hasProxy || vpnActive
        // 未开启系统 VPN 且无本地代理时 0ms 直接返回 false，彻底杜绝移动蜂窝网 DNS 黑洞阻塞启动
        if (!hasAnyVpn) return false
        val endpoints = listOf(
            "https://www.googleapis.com/generate_204",
            "https://www.gstatic.com/generate_204"
        )
        for (ep in endpoints) {
            try {
                val target = URL(ep)
                val conn = if (hasProxy) {
                    val parsed = URL(proxyUrl)
                    val pPort = if (parsed.port > 0) parsed.port else 7890
                    val javaProxy = Proxy(Proxy.Type.HTTP, InetSocketAddress(parsed.host, pPort))
                    target.openConnection(javaProxy) as HttpURLConnection
                } else {
                    target.openConnection() as HttpURLConnection
                }
                conn.connectTimeout = 3500
                conn.readTimeout = 3800
                conn.instanceFollowRedirects = false
                conn.requestMethod = "GET"
                val code = conn.responseCode
                conn.disconnect()
                if (code in 200..399) return true
            } catch (_: Throwable) {
            }
        }
        return false
    }

    private fun syncAndroidProxyMarker(dataDir: File, aliveProxy: String?) {
        try {
            val marker = File(dataDir, ANDROID_PROXY_MARKER)
            if (!aliveProxy.isNullOrBlank()) {
                emptyProxyGlitchCount = 0
                marker.writeText(aliveProxy)
            } else if (marker.exists()) {
                // 若系统仍有默认代理配置（瞬时负载繁忙），容忍 2 轮不删除标记文件
                val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
                val sysHasProxy = cm?.defaultProxy?.host?.isNotBlank() == true
                if (sysHasProxy && emptyProxyGlitchCount < 2) {
                    emptyProxyGlitchCount += 1
                } else {
                    emptyProxyGlitchCount = 0
                    marker.delete()
                }
            }
        } catch (_: Throwable) {
        }
    }

    private fun prepareOpenListConfig(dataDir: File, tempDir: File, bleveDir: File) {
        try {
            val cfgFile = File(dataDir, "config.json")
            val root = if (cfgFile.exists()) {
                runCatching { JSONObject(cfgFile.readText()) }.getOrElse { JSONObject() }
            } else {
                JSONObject()
            }
            root.put("temp_dir", tempDir.absolutePath)
            root.put("bleve_dir", bleveDir.absolutePath)

            val dbObj = root.optJSONObject("database")
            if (dbObj != null) {
                val dbType = dbObj.optString("type", "sqlite3")
                if (dbType.isEmpty() || dbType.equals("sqlite3", ignoreCase = true)) {
                    dbObj.put("db_file", File(dataDir, "data.db").absolutePath)
                    root.put("database", dbObj)
                }
            }

            val logObj = root.optJSONObject("log")
            if (logObj != null) {
                logObj.put("name", File(File(dataDir, "log"), "log.log").absolutePath)
                root.put("log", logObj)
            }

            val scheme = root.optJSONObject("scheme") ?: JSONObject()
            scheme.put("address", "127.0.0.1")
            if (!scheme.has("http_port")) {
                scheme.put("http_port", 5244)
            }
            root.put("scheme", scheme)

            cfgFile.writeText(root.toString(2))
        } catch (e: Exception) {
            Log.w(TAG, "初始化 OpenList config.json 异常: ${e.message}")
        }
    }

    private fun detectAliveSystemHttpProxy(): String? {
        try {
            val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
            val proxyInfo = cm?.defaultProxy
            if (proxyInfo != null && !proxyInfo.host.isNullOrBlank() && proxyInfo.port > 0) {
                val host = proxyInfo.host!!
                val port = proxyInfo.port
                if (isTcpEndpointAlive(host, port, 450)) {
                    return "http://$host:$port"
                }
            }
        } catch (_: Exception) {
        }

        val propHost = System.getProperty("http.proxyHost")
        val propPort = System.getProperty("http.proxyPort")?.toIntOrNull()
        if (!propHost.isNullOrBlank() && propPort != null && propPort > 0) {
            if (isTcpEndpointAlive(propHost, propPort, 450)) {
                return "http://$propHost:$propPort"
            }
        }
        return null
    }

    private fun isTcpEndpointAlive(host: String, port: Int, timeoutMs: Int): Boolean {
        for (attempt in 0..1) {
            try {
                Socket().use { sock ->
                    sock.connect(InetSocketAddress(host, port), timeoutMs)
                    return true
                }
            } catch (e: java.net.ConnectException) {
                return false
            } catch (_: Throwable) {
                if (attempt == 0) {
                    try {
                        Thread.sleep(60L)
                    } catch (_: InterruptedException) {
                        return false
                    }
                }
            }
        }
        return false
    }

    private fun isLocalPortResponding(port: Int): Boolean {
        return try {
            val conn = (URL("http://127.0.0.1:$port/api/public/settings").openConnection() as HttpURLConnection).apply {
                connectTimeout = 500
                readTimeout = 500
                requestMethod = "GET"
            }
            val code = conn.responseCode
            conn.disconnect()
            code in 200..299
        } catch (_: Exception) {
            false
        }
    }

    private fun isProcessAliveCompat(proc: Process): Boolean {
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            proc.isAlive
        } else {
            try {
                proc.exitValue()
                false
            } catch (_: IllegalThreadStateException) {
                true
            }
        }
    }

    private fun acquireTemporaryOAuthWakeLock() {
        try {
            val pm = getSystemService(Context.POWER_SERVICE) as? PowerManager ?: return
            val wl = oauthWakeLock ?: pm.newWakeLock(
                PowerManager.PARTIAL_WAKE_LOCK,
                "PureCloud:OAuthLoopbackGuard"
            ).apply {
                setReferenceCounted(false)
                oauthWakeLock = this
            }
            wl.acquire(5 * 60 * 1000L)
        } catch (e: Throwable) {
            Log.w(TAG, "获取 OAuth 临时保活锁受限: ${e.message}")
        }
    }

    private fun releaseOAuthWakeLock() {
        try {
            val wl = oauthWakeLock
            if (wl != null && wl.isHeld) {
                wl.release()
            }
        } catch (_: Throwable) {
        }
    }

    private fun restartOpenListSubprocessOnly() {
        val proc = openlistProcess
        openlistProcess = null
        if (proc != null) {
            try {
                proc.destroy()
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    if (!proc.waitFor(1500, TimeUnit.MILLISECONDS)) {
                        proc.destroyForcibly()
                    }
                }
            } catch (e: Exception) {
                Log.w(TAG, "热重启前终止旧 OpenList 进程异常: ${e.message}")
            }
        }
        spawnOpenListProcess()
    }

    private fun stopOpenListCleanly() {
        if (wp00aRequested(null)) return
        releaseOAuthWakeLock()
        running.set(false)
        watchdogThread?.interrupt()
        watchdogThread = null

        val proc = openlistProcess
        openlistProcess = null
        if (proc != null) {
            try {
                proc.destroy()
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    if (!proc.waitFor(1500, TimeUnit.MILLISECONDS)) {
                        proc.destroyForcibly()
                    }
                }
            } catch (e: Exception) {
                Log.w(TAG, "终止 OpenList 进程异常: ${e.message}")
            }
        }

        // 同步优雅关闭按需拉起的内嵌 Tailscale 隧道进程（若运行中）
        runCatching {
            val conn = (URL("http://127.0.0.1:5246/shutdown").openConnection() as HttpURLConnection).apply {
                connectTimeout = 350
                readTimeout = 350
                requestMethod = "POST"
            }
            conn.responseCode
            conn.disconnect()
        }
    }

    private fun ensureNotificationChannel() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val mgr = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
            val channel = NotificationChannel(
                CHANNEL_ID,
                "PureCloud 后台服务",
                NotificationManager.IMPORTANCE_LOW
            ).apply {
                description = "保持网盘访问与后台传输稳定运行"
                setShowBadge(false)
            }
            mgr.createNotificationChannel(channel)
        }
    }

    private fun buildForegroundNotification(contentText: String): Notification {
        val openAppIntent = Intent(this, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val contentPending = PendingIntent.getActivity(
            this,
            0,
            openAppIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )

        val stopIntent = Intent(this, OpenListForegroundService::class.java).apply {
            action = ACTION_STOP
        }
        val stopPending = PendingIntent.getService(
            this,
            1,
            stopIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )

        return NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(R.mipmap.ic_launcher)
            .setContentTitle("PureCloud")
            .setContentText(contentText)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setContentIntent(contentPending)
            .addAction(0, "停止服务", stopPending)
            .build()
    }
}
