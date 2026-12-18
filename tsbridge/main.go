package main

import (
	"context"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"log"
	"net"
	"net/http"
	"os"
	"os/signal"
	"path/filepath"
	"runtime"
	"sort"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"time"

	_ "golang.org/x/crypto/x509roots/fallback"
	"tailscale.com/ipn"
	"tailscale.com/tailcfg"
	"tailscale.com/tsnet"
)

type PeerDTO struct {
	ID          string `json:"id"`
	Hostname    string `json:"hostname"`
	DNSName     string `json:"dns_name"`
	IP          string `json:"ip"`
	OS          string `json:"os"`
	Online      bool   `json:"online"`
	SameAccount bool   `json:"same_account"`
	CurAddr     string `json:"cur_addr"`
	Relay       string `json:"relay"`
}

type StatusDTO struct {
	State        string    `json:"state"`
	BackendState string    `json:"backend_state"`
	LoggedIn     bool      `json:"logged_in"`
	SelfIP       string    `json:"self_ip"`
	SelfDNSName  string    `json:"self_dns_name"`
	Hostname     string    `json:"hostname"`
	TailnetName  string    `json:"tailnet_name"`
	AuthURL      string    `json:"auth_url"`
	ControlPort  int       `json:"control_port"`
	ProxyPort    int       `json:"proxy_port"`
	TargetHost   string    `json:"target_host"`
	TargetPort   int       `json:"target_port"`
	ActiveRoute  string    `json:"active_route,omitempty"`
	Peers        []PeerDTO `json:"peers"`
	LastError    string    `json:"last_error"`
	Running      bool      `json:"running"`
}

type ConnectReq struct {
	AuthKey     string `json:"auth_key"`
	Hostname    string `json:"hostname"`
	Interactive bool   `json:"interactive"`
}

type TargetReq struct {
	Host string `json:"host"`
	Port int    `json:"port"`
}

type ProbeReq struct {
	Host      string `json:"host"`
	Port      int    `json:"port"`
	TimeoutMs int    `json:"timeout_ms"`
}

type ProbeResp struct {
	OK        bool   `json:"ok"`
	LatencyMs int64  `json:"latency_ms"`
	TotalMs   int64  `json:"total_ms,omitempty"`
	Route     string `json:"route,omitempty"`
	ProxyPort int    `json:"proxy_port,omitempty"`
	Target    string `json:"target"`
	Error     string `json:"error,omitempty"`
}

type Bridge struct {
	libraryMu         sync.Mutex
	libraryListener   net.Listener
	libraryListenPort int
	filesListener     net.Listener
	filesListenPort   int
	syncHostPort      int
	filesHostPort     int
	syncHostSecret    string
	mu                sync.RWMutex
	stateDir     string
	hostname     string
	controlPort  int
	proxyPort    int
	targetHost   string
	targetPort   int
	server       *tsnet.Server
	watchCancel  context.CancelFunc
	backendState string
	authURL      string
	lastError    string
	stopping     bool

	readyCh          chan struct{}
	readyClosed      bool
	lanTargetKey     string
	lanCandidates    []string
	lanUpdatedAt     time.Time
	fastLanTargetKey string
	fastLanAddr      string
	fastLanUntil     time.Time
	activeRoute      string

	shutdownFn func()
	bufPool    sync.Pool
}

func newBridge(stateDir, hostname string, controlPort, proxyPort int, targetHost string, targetPort int) *Bridge {
	return &Bridge{
		stateDir:     stateDir,
		hostname:     sanitizeHostname(hostname),
		controlPort:  controlPort,
		proxyPort:    proxyPort,
		targetHost:   strings.TrimSpace(targetHost),
		targetPort:   targetPort,
		backendState: "Stopped",
		readyCh:      make(chan struct{}),
		bufPool: sync.Pool{
			New: func() any {
				b := make([]byte, 256*1024)
				return &b
			},
		},
	}
}

func tuneTCPConn(c net.Conn) {
	tc, ok := c.(*net.TCPConn)
	if !ok || tc == nil {
		return
	}
	_ = tc.SetNoDelay(true)
	_ = tc.SetKeepAlive(true)
	_ = tc.SetKeepAlivePeriod(20 * time.Second)
	_ = tc.SetReadBuffer(1024 * 1024)
	_ = tc.SetWriteBuffer(1024 * 1024)
}

func (b *Bridge) signalReadyLocked() {
	if b.readyCh != nil && !b.readyClosed {
		close(b.readyCh)
		b.readyClosed = true
	}
}

func (b *Bridge) resetReadyLocked() {
	b.readyCh = make(chan struct{})
	b.readyClosed = false
}

func isPrivateLanIPv4(ip net.IP) bool {
	v4 := ip.To4()
	if v4 == nil || v4.IsLoopback() || v4.IsLinkLocalUnicast() || v4.IsUnspecified() {
		return false
	}
	if v4[0] == 10 {
		return true
	}
	if v4[0] == 172 && v4[1] >= 16 && v4[1] <= 31 {
		return true
	}
	if v4[0] == 192 && v4[1] == 168 {
		return true
	}
	return false
}

func collectLocalPrivateSubnets(stateDir string) []*net.IPNet {
	var nets []*net.IPNet
	seen := make(map[string]bool)
	addNet := func(n *net.IPNet) {
		if n == nil || n.IP == nil {
			return
		}
		v4 := n.IP.To4()
		if v4 == nil || !isPrivateLanIPv4(v4) {
			return
		}
		cloned := &net.IPNet{IP: v4.Mask(n.Mask), Mask: n.Mask}
		key := cloned.String()
		if !seen[key] {
			seen[key] = true
			nets = append(nets, cloned)
		}
	}

	if strings.TrimSpace(stateDir) != "" {
		snapPath := filepath.Join(filepath.Dir(stateDir), "android_net_ifaces.json")
		if raw, err := os.ReadFile(snapPath); err == nil && len(raw) > 0 {
			var snap androidNetSnapshot
			if json.Unmarshal(raw, &snap) == nil {
				for _, rec := range snap.Interfaces {
					if !rec.Up || rec.Loopback {
						continue
					}
					for _, cidr := range rec.Addrs {
						if ipNet := parseCIDRToIPNet(cidr); ipNet != nil {
							addNet(ipNet)
						}
					}
				}
			}
		}
	}

	for _, ip := range probeLocalIPsWithoutNetlink() {
		if v4 := ip.To4(); v4 != nil && isPrivateLanIPv4(v4) {
			addNet(&net.IPNet{IP: v4, Mask: net.CIDRMask(24, 32)})
		}
	}
	return nets
}

func isLikelyVirtualBridgeIPv4(ip net.IP) bool {
	v4 := ip.To4()
	if v4 == nil {
		return false
	}
	// Docker 默认网桥 172.17.0.0/16 及常见 WSL/Hyper-V 默认次要网段降权（仍保留但排在真实热点/Wi-Fi 后）
	return v4[0] == 172 && v4[1] == 17
}

func prioritizeLanCandidates(addrs []string, localNets []*net.IPNet) []string {
	type cand struct {
		ip       string
		priority int
		order    int
	}
	seen := make(map[string]bool)
	var list []cand
	idx := 0
	for _, raw := range addrs {
		s := strings.TrimSpace(raw)
		if s == "" {
			continue
		}
		host := s
		if h, _, err := net.SplitHostPort(s); err == nil {
			host = h
		}
		ip := net.ParseIP(strings.Trim(host, "[]"))
		if ip == nil || !isPrivateLanIPv4(ip) {
			continue
		}
		v4 := ip.To4()
		v4Str := v4.String()
		if seen[v4Str] {
			continue
		}
		seen[v4Str] = true
		prio := 1
		sameSub := false
		for _, ln := range localNets {
			if ln != nil && ln.Contains(v4) {
				sameSub = true
				break
			}
		}
		if sameSub {
			prio = 0
		} else if isLikelyVirtualBridgeIPv4(v4) {
			prio = 2
		}
		list = append(list, cand{ip: v4Str, priority: prio, order: idx})
		idx++
	}
	sort.Slice(list, func(i, j int) bool {
		if list[i].priority != list[j].priority {
			return list[i].priority < list[j].priority
		}
		return list[i].order < list[j].order
	})
	maxKeep := 8
	if len(list) > maxKeep {
		list = list[:maxKeep]
	}
	out := make([]string, 0, len(list))
	for _, c := range list {
		out = append(out, c.ip)
	}
	return out
}

func extractLanIPsFromAddrStrings(addrs []string) []string {
	return prioritizeLanCandidates(addrs, nil)
}

func defaultNodeHostnameForOS(goos string) string {
	if strings.EqualFold(strings.TrimSpace(goos), "android") {
		return "purecloud-mobile"
	}
	return "purecloud-desktop"
}

func defaultNodeHostname() string {
	return defaultNodeHostnameForOS(runtime.GOOS)
}

func isSameTailscaleAccount(selfUserID, peerUserID, peerSharer tailcfg.UserID, hasTags bool) bool {
	if selfUserID == 0 || peerUserID == 0 {
		return false
	}
	if hasTags || peerSharer != 0 {
		return false
	}
	return peerUserID == selfUserID
}

func sanitizeHostname(raw string) string {
	s := strings.TrimSpace(strings.ToLower(raw))
	if s == "" || s == "cloudglass-mobile" || s == "cloudglass-desktop" {
		return defaultNodeHostname()
	}
	var b strings.Builder
	for _, r := range s {
		if (r >= 'a' && r <= 'z') || (r >= '0' && r <= '9') || r == '-' {
			b.WriteRune(r)
		} else if r == '_' || r == ' ' {
			b.WriteByte('-')
		}
	}
	out := strings.Trim(b.String(), "-")
	if out == "" || out == "cloudglass-mobile" || out == "cloudglass-desktop" {
		return defaultNodeHostname()
	}
	if len(out) > 48 {
		out = out[:48]
	}
	return out
}

func hasExistingState(stateDir string) bool {
	entries, err := os.ReadDir(stateDir)
	if err != nil {
		return false
	}
	for _, e := range entries {
		name := strings.ToLower(e.Name())
		if strings.Contains(name, "tailscaled.state") || strings.HasSuffix(name, ".state") {
			if info, err := e.Info(); err == nil && info.Size() > 32 {
				return true
			}
		}
	}
	return false
}

// 仅在缺失 /etc/resolv.conf 的非 Windows、非 Android 精简 Linux 环境中注入纯 Go DNS 兜底；
// Android (GOOS=android, CGO_ENABLED=1) 必须保留系统 Bionic getaddrinfo (netd) 解析，
// 才能原生兼容 5G、Wi-Fi 与 Fake-IP 代理/梯子 VPN 隧道的 DNS 路由。
func installFallbackDNS() {
	if runtime.GOOS == "windows" || runtime.GOOS == "android" {
		return
	}
	if _, err := os.Stat("/etc/resolv.conf"); err == nil {
		return
	}
	dnsServers := []string{
		"223.5.5.5:53",
		"119.29.29.29:53",
		"8.8.8.8:53",
		"1.1.1.1:53",
	}
	dialer := &net.Dialer{Timeout: 3 * time.Second}
	net.DefaultResolver = &net.Resolver{
		PreferGo: true,
		Dial: func(ctx context.Context, network, address string) (net.Conn, error) {
			var lastErr error
			for _, srv := range dnsServers {
				conn, err := dialer.DialContext(ctx, network, srv)
				if err == nil {
					return conn, nil
				}
				lastErr = err
			}
			if lastErr != nil {
				return nil, lastErr
			}
			return dialer.DialContext(ctx, network, address)
		},
	}
}

func (b *Bridge) ensureStarted(authKey string, hostname string, interactive bool) error {
	b.mu.Lock()
	if b.stopping {
		b.mu.Unlock()
		return errors.New("bridge is shutting down")
	}

	if strings.TrimSpace(hostname) != "" {
		b.hostname = sanitizeHostname(hostname)
	}
	cleanKey := strings.TrimSpace(authKey)

	// 若传入了新的 AuthKey 且已有运行实例，先平滑重建节点完成新密钥注册
	if cleanKey != "" && b.server != nil {
		b.stopServerLocked()
	}

	if b.server == nil {
		if err := os.MkdirAll(b.stateDir, 0o700); err != nil {
			b.lastError = fmt.Sprintf("创建状态目录失败: %v", err)
			b.mu.Unlock()
			return err
		}
		srv := &tsnet.Server{
			Hostname: b.hostname,
			Dir:      b.stateDir,
			AuthKey:  cleanKey,
			Logf: func(format string, args ...any) {
				// 静默常规调试日志，仅在排查阶段输出精简错误，避免 Android 管道阻塞
				msg := fmt.Sprintf(format, args...)
				if strings.Contains(msg, "AuthURL is ") {
					if idx := strings.Index(msg, "https://"); idx >= 0 {
						u := strings.Fields(msg[idx:])[0]
						b.mu.Lock()
						b.authURL = strings.TrimSpace(u)
						b.mu.Unlock()
					}
				}
			},
		}
		if err := srv.Start(); err != nil {
			b.lastError = fmt.Sprintf("启动内嵌 Tailscale 引擎失败: %v", err)
			b.mu.Unlock()
			return err
		}
		b.server = srv
		b.backendState = "Starting"
		b.lastError = ""
		b.resetReadyLocked()
		if cleanKey != "" {
			b.authURL = ""
		}

		watchCtx, cancel := context.WithCancel(context.Background())
		b.watchCancel = cancel
		go b.watchIPNBus(watchCtx, srv)
	}

	srv := b.server
	b.mu.Unlock()

	if interactive && cleanKey == "" {
		ctx, cancel := context.WithTimeout(context.Background(), 8*time.Second)
		defer cancel()
		if lc, err := srv.LocalClient(); err == nil {
			if st, err := lc.StatusWithoutPeers(ctx); err == nil {
				if st.AuthURL != "" {
					b.mu.Lock()
					b.authURL = st.AuthURL
					b.mu.Unlock()
				}
				if st.BackendState != "Running" {
					_ = lc.StartLoginInteractive(ctx)
				}
			} else {
				_ = lc.StartLoginInteractive(ctx)
			}
		}
	}

	return nil
}

func (b *Bridge) watchIPNBus(ctx context.Context, srv *tsnet.Server) {
	// 等待 LocalClient 就绪（最多重试几次）
	for i := 0; i < 20; i++ {
		if ctx.Err() != nil {
			return
		}
		client, err := srv.LocalClient()
		if err == nil && client != nil {
			watcher, wErr := client.WatchIPNBus(ctx, ipn.NotifyInitialState)
			if wErr == nil {
				defer watcher.Close()
				for {
					n, err := watcher.Next()
					if err != nil {
						return
					}
					b.mu.Lock()
					if b.server != srv {
						b.mu.Unlock()
						return
					}
					var triggerPrewarm bool
					var triggerSyncListeners bool
					if n.State != nil {
						stStr := n.State.String()
						prevState := b.backendState
						b.backendState = stStr
						if stStr == "Running" {
							b.authURL = ""
							b.lastError = ""
							b.signalReadyLocked()
							if prevState != "Running" {
								if b.targetHost != "" {
									triggerPrewarm = true
								}
								triggerSyncListeners = true
							}
						} else if stStr == "NeedsLogin" {
							b.signalReadyLocked()
						}
					}
					if n.BrowseToURL != nil && strings.TrimSpace(*n.BrowseToURL) != "" {
						b.authURL = strings.TrimSpace(*n.BrowseToURL)
					}
					if n.ErrMessage != nil && strings.TrimSpace(*n.ErrMessage) != "" {
						b.lastError = strings.TrimSpace(*n.ErrMessage)
					}
					b.mu.Unlock()
					if triggerPrewarm {
						go b.prewarmTargetAsync()
					}
					if triggerSyncListeners {
						go b.reapplySyncListenersAsync()
					}
				}
			}
		}
		time.Sleep(250 * time.Millisecond)
	}
}

func (b *Bridge) stopServerLocked() {
	b.closeSyncListeners()
	if b.watchCancel != nil {
		b.watchCancel()
		b.watchCancel = nil
	}
	if b.server != nil {
		_ = b.server.Close()
		b.server = nil
	}
	b.backendState = "Stopped"
	b.authURL = ""
	b.resetReadyLocked()
	b.lanTargetKey = ""
	b.lanCandidates = nil
	b.fastLanTargetKey = ""
	b.fastLanAddr = ""
	b.fastLanUntil = time.Time{}
}

func (b *Bridge) logoutAndReset() error {
	b.mu.Lock()
	srv := b.server
	b.mu.Unlock()

	if srv != nil {
		if lc, err := srv.LocalClient(); err == nil {
			ctx, cancel := context.WithTimeout(context.Background(), 4*time.Second)
			_ = lc.Logout(ctx)
			cancel()
		}
	}

	b.mu.Lock()
	b.stopServerLocked()
	stateDir := b.stateDir
	b.lastError = ""
	b.mu.Unlock()

	// 清理持久化节点状态文件以便干净切换账号
	if entries, err := os.ReadDir(stateDir); err == nil {
		for _, e := range entries {
			_ = os.RemoveAll(filepath.Join(stateDir, e.Name()))
		}
	}
	return nil
}

func (b *Bridge) getStatus() StatusDTO {
	b.mu.RLock()
	srv := b.server
	dto := StatusDTO{
		State:        "stopped",
		BackendState: b.backendState,
		Hostname:     b.hostname,
		AuthURL:      b.authURL,
		ControlPort:  b.controlPort,
		ProxyPort:    b.proxyPort,
		TargetHost:   b.targetHost,
		TargetPort:   b.targetPort,
		ActiveRoute:  b.activeRoute,
		Peers:        make([]PeerDTO, 0),
		LastError:    b.lastError,
		Running:      false,
	}
	b.mu.RUnlock()

	if srv == nil {
		if hasExistingState(b.stateDir) {
			dto.State = "standby"
		} else {
			dto.State = "unconfigured"
		}
		return dto
	}

	lc, err := srv.LocalClient()
	if err != nil {
		dto.State = "starting"
		return dto
	}

	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	st, err := lc.Status(ctx)
	if err != nil {
		dto.State = "starting"
		return dto
	}

	dto.BackendState = st.BackendState
	if st.AuthURL != "" {
		dto.AuthURL = st.AuthURL
		b.mu.Lock()
		b.authURL = st.AuthURL
		b.mu.Unlock()
	}
	if st.CurrentTailnet != nil {
		dto.TailnetName = st.CurrentTailnet.Name
	}

	if st.Self != nil {
		dto.SelfDNSName = strings.TrimSuffix(st.Self.DNSName, ".")
		for _, ip := range st.Self.TailscaleIPs {
			if ip.Is4() {
				dto.SelfIP = ip.String()
				break
			}
		}
		if dto.SelfIP == "" && len(st.Self.TailscaleIPs) > 0 {
			dto.SelfIP = st.Self.TailscaleIPs[0].String()
		}
	}

	for _, p := range st.Peer {
		if p == nil {
			continue
		}
		var peerIP string
		for _, ip := range p.TailscaleIPs {
			if ip.Is4() {
				peerIP = ip.String()
				break
			}
		}
		if peerIP == "" && len(p.TailscaleIPs) > 0 {
			peerIP = p.TailscaleIPs[0].String()
		}
		if peerIP == "" {
			continue
		}
		sameAccount := st.Self != nil && isSameTailscaleAccount(
			st.Self.UserID,
			p.UserID,
			p.AltSharerUserID,
			p.Tags != nil && p.Tags.Len() > 0,
		)
		dto.Peers = append(dto.Peers, PeerDTO{
			ID:          string(p.ID),
			Hostname:    p.HostName,
			DNSName:     strings.TrimSuffix(p.DNSName, "."),
			IP:          peerIP,
			OS:          p.OS,
			Online:      p.Online,
			SameAccount: sameAccount,
			CurAddr:     p.CurAddr,
			Relay:       p.Relay,
		})
	}

	sort.Slice(dto.Peers, func(i, j int) bool {
		if dto.Peers[i].Online != dto.Peers[j].Online {
			return dto.Peers[i].Online
		}
		iDesktop := isDesktopOS(dto.Peers[i].OS)
		jDesktop := isDesktopOS(dto.Peers[j].OS)
		if iDesktop != jDesktop {
			return iDesktop
		}
		return strings.ToLower(dto.Peers[i].Hostname) < strings.ToLower(dto.Peers[j].Hostname)
	})

	switch st.BackendState {
	case "Running":
		dto.State = "running"
		dto.LoggedIn = true
		dto.Running = true
		dto.AuthURL = ""
	case "NeedsLogin":
		dto.State = "needs_login"
		dto.LoggedIn = false
	case "Starting", "NeedsMachineAuth":
		dto.State = "starting"
		dto.LoggedIn = st.BackendState == "Starting" && dto.SelfIP != ""
	case "Stopped", "NoState":
		dto.State = "stopped"
	default:
		dto.State = strings.ToLower(st.BackendState)
	}

	return dto
}

func isDesktopOS(osName string) bool {
	low := strings.ToLower(strings.TrimSpace(osName))
	return low == "windows" || low == "macos" || low == "linux"
}

func (b *Bridge) setTarget(host string, port int) (string, int, error) {
	cleanHost := strings.TrimSpace(host)
	cleanHost = strings.TrimPrefix(cleanHost, "http://")
	cleanHost = strings.TrimPrefix(cleanHost, "https://")
	if slash := strings.IndexByte(cleanHost, '/'); slash >= 0 {
		cleanHost = cleanHost[:slash]
	}
	if h, pStr, err := net.SplitHostPort(cleanHost); err == nil && h != "" {
		cleanHost = h
		if p, pErr := strconv.Atoi(pStr); pErr == nil && p > 0 && port <= 0 {
			port = p
		}
	}
	if cleanHost == "" {
		return "", 0, errors.New("目标电脑地址不能为空")
	}
	if port <= 0 || port > 65535 {
		port = 5244
	}
	b.mu.Lock()
	changed := b.targetHost != cleanHost || b.targetPort != port
	b.targetHost = cleanHost
	b.targetPort = port
	if changed {
		b.lanTargetKey = ""
		b.lanCandidates = nil
		b.fastLanTargetKey = ""
		b.fastLanAddr = ""
		b.fastLanUntil = time.Time{}
		b.activeRoute = ""
	}
	isRunning := b.server != nil && b.backendState == "Running"
	b.mu.Unlock()
	if changed && isRunning {
		go b.prewarmTargetAsync()
	}
	return cleanHost, port, nil
}

func (b *Bridge) refreshLanCandidatesForHost(ctx context.Context, srv *tsnet.Server, host string) []string {
	cleanHost := strings.ToLower(strings.TrimSpace(host))
	if cleanHost == "" || srv == nil {
		return nil
	}
	b.mu.RLock()
	cacheTTL := 15 * time.Second
	if len(b.lanCandidates) == 0 {
		cacheTTL = 3 * time.Second
	}
	if b.lanTargetKey == cleanHost && time.Since(b.lanUpdatedAt) < cacheTTL {
		copied := make([]string, len(b.lanCandidates))
		copy(copied, b.lanCandidates)
		b.mu.RUnlock()
		return copied
	}
	stateDir := b.stateDir
	b.mu.RUnlock()

	lc, err := srv.LocalClient()
	if err != nil {
		return nil
	}
	stCtx, cancel := context.WithTimeout(ctx, 1200*time.Millisecond)
	defer cancel()
	st, err := lc.Status(stCtx)
	if err != nil || st == nil {
		return nil
	}

	var matchedAddrs []string
	for _, p := range st.Peer {
		if p == nil {
			continue
		}
		matched := strings.EqualFold(p.HostName, cleanHost) ||
			strings.EqualFold(strings.TrimSuffix(p.DNSName, "."), cleanHost)
		if !matched {
			for _, ip := range p.TailscaleIPs {
				if strings.EqualFold(ip.String(), cleanHost) {
					matched = true
					break
				}
			}
		}
		if matched {
			if strings.TrimSpace(p.CurAddr) != "" {
				matchedAddrs = append(matchedAddrs, p.CurAddr)
			}
			matchedAddrs = append(matchedAddrs, p.Addrs...)
			break
		}
	}

	localNets := collectLocalPrivateSubnets(stateDir)
	lanIPs := prioritizeLanCandidates(matchedAddrs, localNets)
	b.mu.Lock()
	b.lanTargetKey = cleanHost
	b.lanCandidates = lanIPs
	b.lanUpdatedAt = time.Now()
	b.mu.Unlock()
	return lanIPs
}

func (b *Bridge) getCachedFastLan(targetKey string) string {
	b.mu.RLock()
	defer b.mu.RUnlock()
	if b.fastLanTargetKey == targetKey && b.fastLanAddr != "" && time.Now().Before(b.fastLanUntil) {
		return b.fastLanAddr
	}
	return ""
}

func (b *Bridge) setCachedFastLan(targetKey, addr string) {
	b.mu.Lock()
	b.fastLanTargetKey = targetKey
	b.fastLanAddr = addr
	b.fastLanUntil = time.Now().Add(60 * time.Second)
	b.activeRoute = "lan_direct"
	b.mu.Unlock()
}

func (b *Bridge) setActiveRoute(route string) {
	b.mu.Lock()
	b.activeRoute = route
	b.mu.Unlock()
}

func (b *Bridge) clearCachedFastLan(targetKey string) {
	b.mu.Lock()
	if b.fastLanTargetKey == targetKey {
		b.fastLanAddr = ""
		b.fastLanUntil = time.Time{}
	}
	b.mu.Unlock()
}

func (b *Bridge) prewarmTargetAsync() {
	b.mu.RLock()
	host := b.targetHost
	port := b.targetPort
	b.mu.RUnlock()
	if host == "" {
		return
	}
	if port <= 0 {
		port = 5244
	}
	ctx, cancel := context.WithTimeout(context.Background(), 6*time.Second)
	defer cancel()
	conn, _, err := b.dialTargetFast(ctx, host, port)
	if err == nil && conn != nil {
		_ = conn.Close()
	}
}

func (b *Bridge) waitRunningServer(ctx context.Context) (*tsnet.Server, error) {
	// 零 IPC 快速通道：后台 watchIPNBus 已收到 Running 时 0ms 直接返回
	b.mu.RLock()
	if b.server != nil && b.backendState == "Running" {
		srv := b.server
		b.mu.RUnlock()
		return srv, nil
	}
	if b.server != nil && b.backendState == "NeedsLogin" {
		b.mu.RUnlock()
		return nil, errors.New("内置 Tailscale 尚未登录授权，请先在「设置 → 设备与电脑」点击登录 Tailscale")
	}
	b.mu.RUnlock()

	if err := b.ensureStarted("", "", false); err != nil {
		return nil, err
	}

	deadline := time.Now().Add(12 * time.Second)
	for {
		b.mu.RLock()
		srv := b.server
		curState := b.backendState
		readyCh := b.readyCh
		b.mu.RUnlock()

		if srv != nil {
			if curState == "Running" {
				return srv, nil
			}
			if curState == "NeedsLogin" {
				return nil, errors.New("内置 Tailscale 尚未登录授权，请先在「设置 → 设备与电脑」点击登录 Tailscale")
			}
			if lc, err := srv.LocalClient(); err == nil {
				stCtx, cancel := context.WithTimeout(ctx, 900*time.Millisecond)
				st, err := lc.StatusWithoutPeers(stCtx)
				cancel()
				if err == nil {
					if st.BackendState == "Running" {
						b.mu.Lock()
						b.backendState = "Running"
						b.signalReadyLocked()
						b.mu.Unlock()
						return srv, nil
					}
					if st.BackendState == "NeedsLogin" {
						b.mu.Lock()
						b.backendState = "NeedsLogin"
						b.signalReadyLocked()
						b.mu.Unlock()
						return nil, errors.New("内置 Tailscale 尚未登录授权，请先在「设置 → 设备与电脑」点击登录 Tailscale")
					}
				}
			}
		}
		if time.Now().After(deadline) || ctx.Err() != nil {
			return nil, errors.New("内置 Tailscale 节点握手超时，请检查手机网络后重试")
		}
		select {
		case <-ctx.Done():
			return nil, ctx.Err()
		case <-readyCh:
			// 状态已变更，立即进入下一轮检查
		case <-time.After(70 * time.Millisecond):
		}
	}
}

// dialTargetFast 智能双路极速建连：
// 1. 若刚验证同局域网直连可用，优先 240ms TCP 直连电脑局域网 IP（5~20ms 毫秒级秒连、千兆满速）；
// 2. 否则并发竞速：从 Tailscale Peer Addrs 自动发现的同网段局域网 IP (380ms 竞速) vs Tailscale WireGuard 隧道，谁先通走谁！
func (b *Bridge) dialTargetFast(ctx context.Context, host string, port int) (net.Conn, string, error) {
	targetKey := fmt.Sprintf("%s:%d", strings.ToLower(strings.TrimSpace(host)), port)
	target := net.JoinHostPort(host, strconv.Itoa(port))

	if cachedLan := b.getCachedFastLan(targetKey); cachedLan != "" {
		lanDialer := &net.Dialer{Timeout: 450 * time.Millisecond, KeepAlive: 20 * time.Second}
		if conn, err := lanDialer.DialContext(ctx, "tcp", cachedLan); err == nil {
			tuneTCPConn(conn)
			b.setActiveRoute("lan_direct")
			return conn, "lan_direct", nil
		}
		b.clearCachedFastLan(targetKey)
	}

	srv, err := b.waitRunningServer(ctx)
	if err != nil {
		return nil, "", err
	}

	// 读取已缓存的局域网候选 IP；若尚未采集则在后台刷新并在本次短超时尝试采集一次
	b.mu.RLock()
	lanIPs := make([]string, len(b.lanCandidates))
	if b.lanTargetKey == strings.ToLower(strings.TrimSpace(host)) {
		copy(lanIPs, b.lanCandidates)
	} else {
		lanIPs = nil
	}
	b.mu.RUnlock()

	if len(lanIPs) == 0 {
		lanIPs = b.refreshLanCandidatesForHost(ctx, srv, host)
	} else {
		go b.refreshLanCandidatesForHost(context.Background(), srv, host)
	}

	if len(lanIPs) == 0 {
		conn, dErr := srv.Dial(ctx, "tcp", target)
		if dErr != nil {
			return nil, "", dErr
		}
		tuneTCPConn(conn)
		b.setActiveRoute("tailscale")
		return conn, "tailscale", nil
	}

	type dialOutcome struct {
		conn  net.Conn
		route string
		addr  string
		err   error
	}

	raceCtx, raceCancel := context.WithCancel(ctx)
	defer raceCancel()

	totalRacers := 1 + len(lanIPs)
	ch := make(chan dialOutcome, totalRacers)

	// 通道 A：同局域网直连竞速（已按同子网优先排序，首候选给予 650ms 稳定握手窗口，其余 420ms）
	for idx, lanIP := range lanIPs {
		lanAddr := net.JoinHostPort(lanIP, strconv.Itoa(port))
		timeout := 420 * time.Millisecond
		if idx == 0 {
			timeout = 650 * time.Millisecond
		}
		go func(addr string, dialTimeout time.Duration) {
			d := &net.Dialer{Timeout: dialTimeout, KeepAlive: 20 * time.Second}
			c, err := d.DialContext(raceCtx, "tcp", addr)
			if err == nil {
				tuneTCPConn(c)
			}
			ch <- dialOutcome{conn: c, route: "lan_direct", addr: addr, err: err}
		}(lanAddr, timeout)
	}

	// 通道 B：Tailscale 用户态 WireGuard / P2P / DERP 穿透
	go func() {
		c, err := srv.Dial(raceCtx, "tcp", target)
		if err == nil {
			tuneTCPConn(c)
		}
		ch <- dialOutcome{conn: c, route: "tailscale", addr: target, err: err}
	}()

	var lastTsErr error
	var lastAnyErr error
	for i := 0; i < totalRacers; i++ {
		res := <-ch
		if res.err == nil && res.conn != nil {
			raceCancel()
			if res.route == "lan_direct" {
				b.setCachedFastLan(targetKey, res.addr)
			} else {
				b.setActiveRoute("tailscale")
			}
			// 异步关闭可能晚一步成功的冗余连接，防止句柄泄漏
			remaining := totalRacers - 1 - i
			if remaining > 0 {
				go func(rem int) {
					for j := 0; j < rem; j++ {
						extra := <-ch
						if extra.conn != nil {
							_ = extra.conn.Close()
						}
					}
				}(remaining)
			}
			return res.conn, res.route, nil
		}
		if res.route == "tailscale" {
			lastTsErr = res.err
		}
		lastAnyErr = res.err
	}

	if lastTsErr != nil {
		return nil, "", lastTsErr
	}
	return nil, "", lastAnyErr
}

func (b *Bridge) probeTarget(host string, port int, timeoutMs int) ProbeResp {
	cleanHost := strings.TrimSpace(host)
	if cleanHost == "" {
		b.mu.RLock()
		cleanHost = b.targetHost
		if port <= 0 {
			port = b.targetPort
		}
		b.mu.RUnlock()
	}
	if port <= 0 {
		port = 5244
	}
	if timeoutMs < 1000 || timeoutMs > 20000 {
		timeoutMs = 7000
	}
	target := net.JoinHostPort(cleanHost, strconv.Itoa(port))
	totalStarted := time.Now()

	ctx, cancel := context.WithTimeout(context.Background(), time.Duration(timeoutMs)*time.Millisecond)
	defer cancel()

	// 若尚未缓存局域网直连，先确保 tsnet 已就绪（已预热时 0ms 通过）
	if b.getCachedFastLan(fmt.Sprintf("%s:%d", strings.ToLower(cleanHost), port)) == "" {
		if _, err := b.waitRunningServer(ctx); err != nil {
			return ProbeResp{
				OK:        false,
				LatencyMs: time.Since(totalStarted).Milliseconds(),
				TotalMs:   time.Since(totalStarted).Milliseconds(),
				ProxyPort: b.proxyPort,
				Target:    target,
				Error:     err.Error(),
			}
		}
	}

	dialStarted := time.Now()
	conn, route, err := b.dialTargetFast(ctx, cleanHost, port)
	dialLatency := time.Since(dialStarted).Milliseconds()
	totalLatency := time.Since(totalStarted).Milliseconds()
	if err != nil {
		return ProbeResp{
			OK:        false,
			LatencyMs: dialLatency,
			TotalMs:   totalLatency,
			ProxyPort: b.proxyPort,
			Target:    target,
			Error:     fmt.Sprintf("连接电脑 %s 失败: %v", target, err),
		}
	}
	_ = conn.Close()
	return ProbeResp{
		OK:        true,
		LatencyMs: dialLatency,
		TotalMs:   totalLatency,
		Route:     route,
		ProxyPort: b.proxyPort,
		Target:    target,
	}
}

func (b *Bridge) pipeBidirectional(localConn, remoteConn net.Conn) {
	var wg sync.WaitGroup
	wg.Add(2)

	// 方向 1：手机客户端 -> 远程电脑
	go func() {
		defer wg.Done()
		bufPtr := b.bufPool.Get().(*[]byte)
		defer b.bufPool.Put(bufPtr)
		_, err := io.CopyBuffer(remoteConn, localConn, *bufPtr)
		if cw, ok := remoteConn.(interface{ CloseWrite() error }); ok {
			_ = cw.CloseWrite()
		}
		if err != nil {
			// 客户端异常断开/取消/超时：立即打断远端阻塞读，避免僵尸下载流继续占用 DERP 隧道带宽
			_ = remoteConn.SetReadDeadline(time.Now())
			_ = remoteConn.Close()
		}
	}()

	// 方向 2：远程电脑 -> 手机客户端
	go func() {
		defer wg.Done()
		bufPtr := b.bufPool.Get().(*[]byte)
		defer b.bufPool.Put(bufPtr)
		_, err := io.CopyBuffer(localConn, remoteConn, *bufPtr)
		if cw, ok := localConn.(interface{ CloseWrite() error }); ok {
			_ = cw.CloseWrite()
		}
		if err != nil {
			// 写入本地客户端失败（例如客户端取消下载已关连接）：立即双向切断，毫秒级释放远程连接！
			_ = localConn.SetReadDeadline(time.Now())
			_ = remoteConn.SetReadDeadline(time.Now())
			_ = remoteConn.Close()
		} else {
			// 远端正常发完响应并 EOF：给客户端 300ms 宽限关闭，防止反向协程无限期阻塞在 localConn.Read
			_ = localConn.SetReadDeadline(time.Now().Add(300 * time.Millisecond))
		}
	}()

	wg.Wait()
}

func (b *Bridge) handleProxyConn(localConn net.Conn) {
	defer localConn.Close()
	tuneTCPConn(localConn)

	b.mu.RLock()
	host := b.targetHost
	port := b.targetPort
	b.mu.RUnlock()

	if host == "" {
		return
	}
	if port <= 0 {
		port = 5244
	}

	dialCtx, cancel := context.WithTimeout(context.Background(), 12*time.Second)
	remoteConn, _, err := b.dialTargetFast(dialCtx, host, port)
	cancel()
	if err != nil {
		return
	}
	defer remoteConn.Close()

	b.pipeBidirectional(localConn, remoteConn)
}

func writeJSON(w http.ResponseWriter, code int, v any) {
	w.Header().Set("Content-Type", "application/json; charset=utf-8")
	w.WriteHeader(code)
	_ = json.NewEncoder(w).Encode(v)
}

func (b *Bridge) buildControlMux() *http.ServeMux {
	mux := http.NewServeMux()
	mux.HandleFunc("/library/forward", b.libraryForward)
	mux.HandleFunc("/library/host", b.libraryHost)
	mux.HandleFunc("/sync/host", b.syncHost)
	mux.HandleFunc("/sync/forward", b.syncForward)

	mux.HandleFunc("/health", func(w http.ResponseWriter, r *http.Request) {
		writeJSON(w, http.StatusOK, map[string]any{
			"ok":           true,
			"control_port": b.controlPort,
			"proxy_port":   b.proxyPort,
		})
	})

	mux.HandleFunc("/status", func(w http.ResponseWriter, r *http.Request) {
		writeJSON(w, http.StatusOK, b.getStatus())
	})

	mux.HandleFunc("/connect", func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost {
			writeJSON(w, http.StatusMethodNotAllowed, map[string]string{"error": "POST required"})
			return
		}
		var req ConnectReq
		_ = json.NewDecoder(r.Body).Decode(&req)
		if err := b.ensureStarted(req.AuthKey, req.Hostname, req.Interactive); err != nil {
			writeJSON(w, http.StatusInternalServerError, map[string]string{"error": err.Error()})
			return
		}
		// 若触发了交互式浏览器登录，耐心等待最多 8.5s 捕获控制面下发的 BrowseToURL（兼容 5G/VPN 跨国握手）
		if req.Interactive && strings.TrimSpace(req.AuthKey) == "" {
			deadline := time.Now().Add(8500 * time.Millisecond)
			for time.Now().Before(deadline) {
				st := b.getStatus()
				if st.AuthURL != "" || st.LoggedIn {
					writeJSON(w, http.StatusOK, st)
					return
				}
				time.Sleep(200 * time.Millisecond)
			}
		}
		writeJSON(w, http.StatusOK, b.getStatus())
	})

	mux.HandleFunc("/target", func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost {
			writeJSON(w, http.StatusMethodNotAllowed, map[string]string{"error": "POST required"})
			return
		}
		var req TargetReq
		if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid json"})
			return
		}
		h, p, err := b.setTarget(req.Host, req.Port)
		if err != nil {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": err.Error()})
			return
		}
		writeJSON(w, http.StatusOK, map[string]any{
			"ok":          true,
			"target_host": h,
			"target_port": p,
			"proxy_port":  b.proxyPort,
		})
	})

	mux.HandleFunc("/probe", func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost {
			writeJSON(w, http.StatusMethodNotAllowed, map[string]string{"error": "POST required"})
			return
		}
		var req ProbeReq
		_ = json.NewDecoder(r.Body).Decode(&req)
		res := b.probeTarget(req.Host, req.Port, req.TimeoutMs)
		writeJSON(w, http.StatusOK, res)
	})

	// 原子合并接口：一次请求完成 setTarget + 登录检查 + 双路极速探活，省掉 2 轮本地控制面往返
	mux.HandleFunc("/prepare", func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost {
			writeJSON(w, http.StatusMethodNotAllowed, map[string]string{"error": "POST required"})
			return
		}
		var req ProbeReq
		if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": "invalid json"})
			return
		}
		h, p, err := b.setTarget(req.Host, req.Port)
		if err != nil {
			writeJSON(w, http.StatusBadRequest, map[string]string{"error": err.Error()})
			return
		}
		res := b.probeTarget(h, p, req.TimeoutMs)
		writeJSON(w, http.StatusOK, res)
	})

	mux.HandleFunc("/logout", func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost {
			writeJSON(w, http.StatusMethodNotAllowed, map[string]string{"error": "POST required"})
			return
		}
		if err := b.logoutAndReset(); err != nil {
			writeJSON(w, http.StatusInternalServerError, map[string]string{"error": err.Error()})
			return
		}
		writeJSON(w, http.StatusOK, b.getStatus())
	})

	mux.HandleFunc("/shutdown", func(w http.ResponseWriter, r *http.Request) {
		writeJSON(w, http.StatusOK, map[string]any{"ok": true})
		go func() {
			time.Sleep(100 * time.Millisecond)
			if b.shutdownFn != nil {
				b.shutdownFn()
			}
		}()
	})

	return mux
}

// Match the reserved inputs in src-tauri/src/paths.rs even if the mode was
// stripped. The native bridge has no experimental entry or trusted issuer.
func hasExperimentInput(args, environ []string) bool {
	for _, entry := range environ {
		key, _, _ := strings.Cut(entry, "=")
		name := strings.ToUpper(key)
		if strings.HasPrefix(name, "WP00A_") || strings.HasPrefix(name, "PURECLOUD_SANDBOX_") ||
			name == "PURECLOUD_SINGLE_INSTANCE_PORT" || name == "CURRENT_WINDOWS_PROFILE" {
			return true
		}
	}
	// flag.Parse stops at the first positional argument or "--".
	for _, arg := range args {
		name, _, _ := strings.Cut(arg, "=")
		name = strings.ToLower(name)
		if strings.HasPrefix(name, "--wp00a") || strings.HasPrefix(name, "-wp00a") {
			return true
		}
	}
	return false
}

func main() {
	if hasExperimentInput(os.Args[1:], os.Environ()) {
		fmt.Fprintln(os.Stderr, "tsbridge: WP-00A experiments are disabled")
		os.Exit(2)
	}

	stateDir := flag.String("state-dir", "./tsnet_state", "persistent tsnet state directory")
	hostname := flag.String("hostname", defaultNodeHostname(), "Tailscale node hostname")
	controlPort := flag.Int("control-port", 5246, "local loopback control HTTP port")
	proxyPort := flag.Int("proxy-port", 5247, "local loopback TCP tunnel proxy port")
	authKey := flag.String("auth-key", "", "optional Tailscale auth key")
	targetHost := flag.String("target-host", "", "initial remote Tailscale host")
	targetPort := flag.Int("target-port", 5244, "initial remote Tailscale port")
	autoStart := flag.Bool("auto-start", true, "auto-start tsnet when saved state or auth-key exists")
	flag.Parse()

	// 关闭 Tailscale 遥测日志上传，减少后台流量消耗与权限警告
	_ = os.Setenv("TS_NO_LOGS_NO_SUPPORT", "true")
	if os.Getenv("SSL_CERT_DIR") == "" && runtime.GOOS != "windows" {
		_ = os.Setenv("SSL_CERT_DIR", "/system/etc/security/cacerts:/apex/com.android.conscrypt/cacerts")
	}

	installFallbackDNS()

	absState, err := filepath.Abs(*stateDir)
	if err != nil {
		absState = *stateDir
	}
	_ = os.MkdirAll(absState, 0o700)
	// 在启动任何 tsnet/netmon 前注册平台安全网卡获取器（修复 Android 11+ netlinkrib: permission denied）
	installPlatformNetmonHook(absState)
	// 将 HOME/XDG/TMP 锁定到 App 私有目录，避免 Android 越权访问 /root 或 /tmp
	if runtime.GOOS != "windows" {
		_ = os.Setenv("HOME", absState)
		_ = os.Setenv("XDG_CONFIG_HOME", absState)
		_ = os.Setenv("XDG_CACHE_HOME", absState)
		_ = os.Setenv("TMPDIR", absState)
	}

	ctrlLn, err := net.Listen("tcp", fmt.Sprintf("127.0.0.1:%d", *controlPort))
	if err != nil {
		log.Fatalf("listen control port %d failed: %v", *controlPort, err)
	}
	proxyLn, err := net.Listen("tcp", fmt.Sprintf("127.0.0.1:%d", *proxyPort))
	if err != nil {
		_ = ctrlLn.Close()
		log.Fatalf("listen proxy port %d failed: %v", *proxyPort, err)
	}

	actualCtrlPort := ctrlLn.Addr().(*net.TCPAddr).Port
	actualProxyPort := proxyLn.Addr().(*net.TCPAddr).Port

	bridge := newBridge(absState, *hostname, actualCtrlPort, actualProxyPort, *targetHost, *targetPort)

	ctx, cancel := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer cancel()
	bridge.shutdownFn = cancel

	ctrlSrv := &http.Server{
		Handler:           bridge.buildControlMux(),
		ReadHeaderTimeout: 10 * time.Second,
	}

	go func() {
		if err := ctrlSrv.Serve(ctrlLn); err != nil && !errors.Is(err, http.ErrServerClosed) {
			log.Printf("control server error: %v", err)
		}
	}()

	go func() {
		for {
			conn, err := proxyLn.Accept()
			if err != nil {
				return
			}
			go bridge.handleProxyConn(conn)
		}
	}()

	// 仅在已有持久化登录凭证或显式传入 auth-key 时自动连网，零授权前绝不盲目消耗电量
	if *autoStart && (strings.TrimSpace(*authKey) != "" || hasExistingState(absState)) {
		go func() {
			_ = bridge.ensureStarted(*authKey, *hostname, false)
		}()
	}

	<-ctx.Done()

	bridge.mu.Lock()
	bridge.stopping = true
	bridge.stopServerLocked()
	bridge.mu.Unlock()

	_ = proxyLn.Close()
	shCtx, shCancel := context.WithTimeout(context.Background(), 2*time.Second)
	_ = ctrlSrv.Shutdown(shCtx)
	shCancel()
}
