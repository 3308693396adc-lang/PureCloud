//go:build android

package main

import (
	"path/filepath"

	"tailscale.com/net/netmon"
)

// installPlatformNetmonHook 在 Android 11+ (API 30+) 上注册零 netlink 的自定义网卡获取器，
// 彻底解决 tsnet.Server.Start() 调用 Go net.Interfaces() 触发 "route ip+net: netlinkrib: permission denied" 的系统限制。
func installPlatformNetmonHook(stateDir string) {
	snapshotPath := filepath.Join(filepath.Dir(stateDir), "android_net_ifaces.json")
	netmon.RegisterInterfaceGetter(func() ([]netmon.Interface, error) {
		ifaces, defaultIface := buildAndroidSafeInterfaces(snapshotPath)
		if defaultIface != "" {
			netmon.UpdateLastKnownDefaultRouteInterface(defaultIface)
		}
		return ifaces, nil
	})
	if _, defaultIface := buildAndroidSafeInterfaces(snapshotPath); defaultIface != "" {
		netmon.UpdateLastKnownDefaultRouteInterface(defaultIface)
	}
}
