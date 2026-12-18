package main

import (
	"encoding/json"
	"net"
	"os"
	"strings"
	"sync"
	"time"

	"tailscale.com/net/netmon"
)

type androidNetIfaceRecord struct {
	Name     string   `json:"name"`
	Index    int      `json:"index"`
	MTU      int      `json:"mtu"`
	Up       bool     `json:"up"`
	Loopback bool     `json:"loopback"`
	Addrs    []string `json:"addrs"`
}

type androidNetSnapshot struct {
	UpdatedAtMs      int64                   `json:"updated_at_ms"`
	DefaultInterface string                  `json:"default_interface"`
	Interfaces       []androidNetIfaceRecord `json:"interfaces"`
}

func parseCIDRToIPNet(raw string) *net.IPNet {
	s := strings.TrimSpace(raw)
	if s == "" {
		return nil
	}
	if idx := strings.IndexByte(s, '%'); idx >= 0 {
		if slash := strings.IndexByte(s[idx:], '/'); slash >= 0 {
			s = s[:idx] + s[idx+slash:]
		} else {
			s = s[:idx]
		}
	}
	if strings.Contains(s, "/") {
		ip, ipNet, err := net.ParseCIDR(s)
		if err != nil || ip == nil || ipNet == nil {
			return nil
		}
		if v4 := ip.To4(); v4 != nil {
			ip = v4
		}
		return &net.IPNet{IP: ip, Mask: ipNet.Mask}
	}
	ip := net.ParseIP(s)
	if ip == nil {
		return nil
	}
	if v4 := ip.To4(); v4 != nil {
		return &net.IPNet{IP: v4, Mask: net.CIDRMask(24, 32)}
	}
	return &net.IPNet{IP: ip, Mask: net.CIDRMask(64, 128)}
}

var (
	udpProbeCacheMu   sync.Mutex
	udpProbeCacheIPs  []net.IP
	udpProbeCacheTime time.Time
)

func probeLocalIPsWithoutNetlink() []net.IP {
	udpProbeCacheMu.Lock()
	if len(udpProbeCacheIPs) > 0 && time.Since(udpProbeCacheTime) < 2500*time.Millisecond {
		cached := make([]net.IP, len(udpProbeCacheIPs))
		copy(cached, udpProbeCacheIPs)
		udpProbeCacheMu.Unlock()
		return cached
	}
	udpProbeCacheMu.Unlock()

	targets := []struct {
		network string
		addr    string
	}{
		{"udp4", "1.1.1.1:80"},
		{"udp4", "223.5.5.5:80"},
		{"udp4", "192.168.1.1:80"},
		{"udp6", "[2606:4700:4700::1111]:80"},
	}

	var wg sync.WaitGroup
	var mu sync.Mutex
	seen := make(map[string]bool)
	var out []net.IP

	for _, t := range targets {
		wg.Add(1)
		go func(network, addr string) {
			defer wg.Done()
			conn, err := net.DialTimeout(network, addr, 220*time.Millisecond)
			if err != nil {
				return
			}
			localAddr := conn.LocalAddr()
			_ = conn.Close()
			ua, ok := localAddr.(*net.UDPAddr)
			if !ok || ua.IP == nil || ua.IP.IsUnspecified() || ua.IP.IsLoopback() {
				return
			}
			ip := ua.IP
			if v4 := ip.To4(); v4 != nil {
				ip = v4
			}
			key := ip.String()
			mu.Lock()
			if !seen[key] {
				seen[key] = true
				out = append(out, ip)
			}
			mu.Unlock()
		}(t.network, t.addr)
	}
	wg.Wait()

	udpProbeCacheMu.Lock()
	udpProbeCacheIPs = make([]net.IP, len(out))
	copy(udpProbeCacheIPs, out)
	udpProbeCacheTime = time.Now()
	udpProbeCacheMu.Unlock()
	return out
}

func isTailscaleCGNATIP(ip net.IP) bool {
	v4 := ip.To4()
	if v4 == nil {
		return false
	}
	return v4[0] == 100 && v4[1] >= 64 && v4[1] <= 127
}

// buildAndroidSafeInterfaces 零 netlink 构建 Android 11+ 安全网卡列表：
// 1. 优先融合 Kotlin ConnectivityManager 原子写入的真实网卡快照（含真实默认路由接口名与 CIDR）；
// 2. 叠加纯 UDP 路由表本地出网 IP 实时探测（应对 Wi-Fi/5G 瞬时切换）；
// 3. 确保每个返回接口的 AltAddrs 均非 nil，彻底杜绝 Tailscale netmon 触发 Go net.Interfaces/netlinkrib 权限拒绝。
func buildAndroidSafeInterfaces(snapshotPath string) ([]netmon.Interface, string) {
	var result []netmon.Interface
	seenIPs := make(map[string]bool)
	hasLoopback := false
	hasUsableNonLoopback := false
	defaultIface := ""
	nextIndex := 1

	if strings.TrimSpace(snapshotPath) != "" {
		if raw, err := os.ReadFile(snapshotPath); err == nil && len(raw) > 0 {
			var snap androidNetSnapshot
			if json.Unmarshal(raw, &snap) == nil {
				defaultIface = strings.TrimSpace(snap.DefaultInterface)
				for _, rec := range snap.Interfaces {
					name := strings.TrimSpace(rec.Name)
					if name == "" {
						continue
					}
					addrs := make([]net.Addr, 0, len(rec.Addrs))
					for _, cidr := range rec.Addrs {
						ipNet := parseCIDRToIPNet(cidr)
						if ipNet == nil {
							continue
						}
						addrs = append(addrs, ipNet)
						seenIPs[ipNet.IP.String()] = true
						if !rec.Loopback && !ipNet.IP.IsLoopback() && !ipNet.IP.IsLinkLocalUnicast() && !isTailscaleCGNATIP(ipNet.IP) {
							hasUsableNonLoopback = true
						}
					}
					if len(addrs) == 0 {
						continue
					}
					flags := net.FlagMulticast
					if rec.Up {
						flags |= net.FlagUp | net.FlagRunning
					}
					if rec.Loopback || name == "lo" {
						flags |= net.FlagLoopback
						hasLoopback = true
					} else {
						flags |= net.FlagBroadcast
					}
					idx := rec.Index
					if idx <= 0 {
						idx = nextIndex
					}
					if idx >= nextIndex {
						nextIndex = idx + 1
					}
					mtu := rec.MTU
					if mtu <= 0 {
						mtu = 1500
					}
					result = append(result, netmon.Interface{
						Interface: &net.Interface{
							Index: idx,
							MTU:   mtu,
							Name:  name,
							Flags: flags,
						},
						AltAddrs: addrs,
					})
					if defaultIface == "" && rec.Up && !rec.Loopback && !strings.HasPrefix(name, "tun") && !strings.HasPrefix(name, "tailscale") {
						defaultIface = name
					}
				}
			}
		}
	}

	// 叠加实时零 netlink UDP 路由探测，补充尚未刷新的当前活跃出网 IP
	var extraAddrs []net.Addr
	for _, ip := range probeLocalIPsWithoutNetlink() {
		if seenIPs[ip.String()] {
			continue
		}
		seenIPs[ip.String()] = true
		var mask net.IPMask
		if ip.To4() != nil {
			mask = net.CIDRMask(24, 32)
		} else {
			mask = net.CIDRMask(64, 128)
		}
		extraAddrs = append(extraAddrs, &net.IPNet{IP: ip, Mask: mask})
		if !ip.IsLoopback() && !ip.IsLinkLocalUnicast() && !isTailscaleCGNATIP(ip) {
			hasUsableNonLoopback = true
		}
	}
	if len(extraAddrs) > 0 {
		ifName := "rmnet0"
		if defaultIface == "" {
			defaultIface = ifName
		}
		result = append(result, netmon.Interface{
			Interface: &net.Interface{
				Index: nextIndex,
				MTU:   1500,
				Name:  ifName,
				Flags: net.FlagUp | net.FlagRunning | net.FlagBroadcast | net.FlagMulticast,
			},
			AltAddrs: extraAddrs,
		})
		nextIndex++
	}

	if !hasLoopback {
		result = append(result, netmon.Interface{
			Interface: &net.Interface{
				Index: nextIndex,
				MTU:   65536,
				Name:  "lo",
				Flags: net.FlagUp | net.FlagLoopback | net.FlagRunning,
			},
			AltAddrs: []net.Addr{
				&net.IPNet{IP: net.IPv4(127, 0, 0, 1), Mask: net.CIDRMask(8, 32)},
				&net.IPNet{IP: net.IPv6loopback, Mask: net.CIDRMask(128, 128)},
			},
		})
		nextIndex++
	}

	// 极端兜底：网络切换瞬态未拿到任何非回环地址时，注入最小活跃占位网卡确保 tsnet 启动永不报错
	if !hasUsableNonLoopback {
		if defaultIface == "" {
			defaultIface = "eth0"
		}
		result = append(result, netmon.Interface{
			Interface: &net.Interface{
				Index: nextIndex,
				MTU:   1500,
				Name:  "eth0",
				Flags: net.FlagUp | net.FlagRunning | net.FlagBroadcast | net.FlagMulticast,
			},
			AltAddrs: []net.Addr{
				&net.IPNet{IP: net.IPv4(10, 0, 0, 2), Mask: net.CIDRMask(24, 32)},
			},
		})
	}

	return result, defaultIface
}
