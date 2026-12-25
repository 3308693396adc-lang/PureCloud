package com.cloudglass.app

import android.content.Context
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.NetworkCapabilities
import android.util.AtomicFile
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.net.Inet4Address
import java.net.Inet6Address
import java.net.NetworkInterface

/** 系统 VPN 与隧道只作为检测线索，Google 是否可达由 Rust 的实际请求确认。 */
internal object AndroidVpnState {
    private fun isActive(context: Context): Boolean {
        try {
            val cm = context.getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
            if (cm != null) {
                val active = cm.activeNetwork?.let { cm.getNetworkCapabilities(it) }
                if (active?.hasTransport(NetworkCapabilities.TRANSPORT_VPN) == true) return true
                @Suppress("DEPRECATION")
                for (network in cm.allNetworks) {
                    if (cm.getNetworkCapabilities(network)
                            ?.hasTransport(NetworkCapabilities.TRANSPORT_VPN) == true) return true
                }
            }
        } catch (_: Exception) {
            // 某些 ROM / 分应用代理不向当前 UID 暴露 VPN NetworkCapabilities。
        }
        return try {
            val interfaces = NetworkInterface.getNetworkInterfaces()
            var found = false
            while (interfaces != null && interfaces.hasMoreElements()) {
                val network = interfaces.nextElement()
                if (network.name.matches(Regex("^(tun|ppp|ipsec|wg)\\d+$")) &&
                    network.isUp && !network.isLoopback && network.inetAddresses.hasMoreElements()) {
                    found = true
                    break
                }
            }
            found
        } catch (_: Exception) {
            false
        }
    }

    /**
     * 通过 Android 官方 ConnectivityManager / NetworkInterface 安全采集本机网卡与默认路由快照，
     * 原子写入 `android_net_ifaces.json` 供内嵌 Go `libtsbridge.so` (tsnet) 读取，
     * 彻底绕开 Android 11+ (API 30+) SELinux 禁止普通进程调用 `netlinkrib` (`RTM_GETLINK`) 的限制。
     */
    private fun writeNetInterfacesSnapshot(context: Context, dataDir: File) {
        try {
            val cm = context.getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
            var defaultIface = ""
            val ifaceMap = LinkedHashMap<String, JSONObject>()

            fun upsertIface(
                name: String,
                index: Int,
                mtu: Int,
                up: Boolean,
                loopback: Boolean,
                cidrs: List<String>
            ) {
                val cleanName = name.trim()
                if (cleanName.isEmpty()) return
                val existing = ifaceMap[cleanName]
                val addrArr = existing?.optJSONArray("addrs") ?: JSONArray()
                val seen = HashSet<String>()
                for (i in 0 until addrArr.length()) {
                    seen.add(addrArr.optString(i))
                }
                for (c in cidrs) {
                    if (c.isNotBlank() && seen.add(c)) {
                        addrArr.put(c)
                    }
                }
                val obj = existing ?: JSONObject().apply {
                    put("name", cleanName)
                    put("index", if (index > 0) index else (ifaceMap.size + 1))
                    put("mtu", if (mtu > 0) mtu else 1500)
                    put("up", up)
                    put("loopback", loopback)
                    put("addrs", addrArr)
                }
                if (mtu > 0) obj.put("mtu", mtu)
                if (up) obj.put("up", true)
                obj.put("addrs", addrArr)
                ifaceMap[cleanName] = obj
            }

            fun collectLinkProperties(lp: LinkProperties?, isPrimaryDefault: Boolean) {
                if (lp == null) return
                val ifName = lp.interfaceName?.trim().orEmpty()
                if (ifName.isEmpty()) return
                if (isPrimaryDefault && defaultIface.isEmpty()) {
                    defaultIface = ifName
                }
                val cidrs = ArrayList<String>()
                for (la in lp.linkAddresses) {
                    val host = la.address?.hostAddress?.substringBefore('%') ?: continue
                    val prefix = la.prefixLength
                    cidrs.add("$host/$prefix")
                }
                val mtu = try {
                    if (android.os.Build.VERSION.SDK_INT >= android.os.Build.VERSION_CODES.Q) lp.mtu else 1500
                } catch (_: Throwable) {
                    1500
                }
                upsertIface(
                    name = ifName,
                    index = 0,
                    mtu = if (mtu > 0) mtu else 1500,
                    up = true,
                    loopback = ifName == "lo",
                    cidrs = cidrs
                )
            }

            if (cm != null) {
                // 先优先把真实底层物理网卡（Wi-Fi / 蜂窝，非 VPN TUN）设为默认路由参考，
                // 防止手机开启系统 VPN 时 activeNetwork=tun0 抢占 defaultIface 干扰 tsnet 物理链路探测。
                @Suppress("DEPRECATION")
                runCatching {
                    for (net in cm.allNetworks) {
                        val caps = cm.getNetworkCapabilities(net)
                        val isVpn = caps?.hasTransport(NetworkCapabilities.TRANSPORT_VPN) == true
                        if (!isVpn) {
                            collectLinkProperties(cm.getLinkProperties(net), isPrimaryDefault = true)
                        }
                    }
                }
                runCatching {
                    val activeNet = cm.activeNetwork
                    if (activeNet != null) {
                        val caps = cm.getNetworkCapabilities(activeNet)
                        val isVpn = caps?.hasTransport(NetworkCapabilities.TRANSPORT_VPN) == true
                        collectLinkProperties(cm.getLinkProperties(activeNet), isPrimaryDefault = !isVpn || defaultIface.isEmpty())
                    }
                }
                @Suppress("DEPRECATION")
                runCatching {
                    for (net in cm.allNetworks) {
                        val caps = cm.getNetworkCapabilities(net)
                        val isVpn = caps?.hasTransport(NetworkCapabilities.TRANSPORT_VPN) == true
                        if (isVpn) {
                            collectLinkProperties(cm.getLinkProperties(net), isPrimaryDefault = defaultIface.isEmpty())
                        }
                    }
                }
            }

            runCatching {
                val enumIfaces = NetworkInterface.getNetworkInterfaces()
                while (enumIfaces != null && enumIfaces.hasMoreElements()) {
                    val ni = enumIfaces.nextElement()
                    val up = runCatching { ni.isUp }.getOrDefault(false)
                    if (!up) continue
                    val lb = runCatching { ni.isLoopback }.getOrDefault(ni.name == "lo")
                    val mtu = runCatching { ni.mtu }.getOrDefault(1500)
                    val cidrs = ArrayList<String>()
                    runCatching {
                        for (ia in ni.interfaceAddresses) {
                            val addr = ia.address ?: continue
                            val host = addr.hostAddress?.substringBefore('%') ?: continue
                            val prefix = ia.networkPrefixLength.toInt().let { p ->
                                if (p in 1..128) p else if (addr is Inet4Address) 24 else if (addr is Inet6Address) 64 else 32
                            }
                            cidrs.add("$host/$prefix")
                        }
                    }
                    if (cidrs.isEmpty()) {
                        val addrs = ni.inetAddresses
                        while (addrs.hasMoreElements()) {
                            val addr = addrs.nextElement()
                            val host = addr.hostAddress?.substringBefore('%') ?: continue
                            val prefix = if (addr is Inet4Address) 24 else 64
                            cidrs.add("$host/$prefix")
                        }
                    }
                    if (cidrs.isNotEmpty()) {
                        upsertIface(ni.name, ni.index, mtu, up, lb, cidrs)
                    }
                }
            }

            val arr = JSONArray()
            for (v in ifaceMap.values) {
                arr.put(v)
            }
            val payload = JSONObject().apply {
                put("updated_at_ms", System.currentTimeMillis())
                put("default_interface", defaultIface)
                put("interfaces", arr)
            }

            val snapshotFile = AtomicFile(File(dataDir, "android_net_ifaces.json"))
            var fos: java.io.FileOutputStream? = null
            try {
                dataDir.mkdirs()
                fos = snapshotFile.startWrite()
                fos.write(payload.toString().toByteArray(Charsets.UTF_8))
                snapshotFile.finishWrite(fos)
            } catch (_: Exception) {
                if (fos != null) snapshotFile.failWrite(fos)
            }
        } catch (_: Throwable) {
            // 网卡快照采集失败时不阻断主流程，tsbridge 内部仍有零 netlink UDP 路由探测兜底
        }
    }

    @Volatile
    private var lastActiveAtMs: Long = 0L
    private const val VPN_DROP_DEBOUNCE_MS: Long = 6_000L

    // Activity 和前台 Service 共用同一把锁，原子替换避免 Rust 读到截断的空文件。
    // 当系统 VPN 从活跃转为不活跃（例如切换节点或 Wi-Fi/5G 切换瞬间重建 TUN）时，
    // 采用 6 秒时间戳防抖（不受多目录双写调用次数影响），彻底避免瞬时闪断误触发 Google Drive 停用。
    @Synchronized
    fun refresh(context: Context, dataDir: File): Boolean {
        val nowMs = System.currentTimeMillis()
        val rawActive = isActive(context)
        val effectiveActive = if (rawActive) {
            lastActiveAtMs = nowMs
            true
        } else if (lastActiveAtMs > 0L && (nowMs - lastActiveAtMs) < VPN_DROP_DEBOUNCE_MS) {
            true
        } else {
            lastActiveAtMs = 0L
            false
        }
        val marker = AtomicFile(File(dataDir, "android_vpn_active.txt"))
        var output: java.io.FileOutputStream? = null
        try {
            dataDir.mkdirs()
            output = marker.startWrite()
            output.write(if (effectiveActive) '1'.code else '0'.code)
            marker.finishWrite(output)
        } catch (_: Exception) {
            if (output != null) marker.failWrite(output)
        }
        writeNetInterfacesSnapshot(context, dataDir)
        return effectiveActive
    }
}
