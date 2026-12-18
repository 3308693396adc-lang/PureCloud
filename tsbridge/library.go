package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/netip"
	"strconv"
	"strings"
	"time"

	"tailscale.com/tsnet"
)

const libraryPath = "/v1/library/exchange"
const maxPacket = (4 << 20) + 256
const maxUnifiedPacket = (8 << 20) + 512

const (
	headerTsSecret   = "X-PureCloud-Tailscale-Secret"
	headerTsPeerHost = "X-PureCloud-Tailscale-Peer-Host"
	headerTsPeerOS   = "X-PureCloud-Tailscale-Peer-OS"
	headerTsPeerIP   = "X-PureCloud-Tailscale-Peer-IP"
)

type verifiedPeer struct {
	Host string
	OS   string
	IP   string
}

type syncHostReq struct {
	SyncPort  int    `json:"sync_port"`
	FilesPort int    `json:"files_port"`
	Secret    string `json:"secret"`
}

func isAllowedUnifiedPath(path string) bool {
	switch path {
	case "/v1/unified/hello", "/v1/unified/library", "/v1/unified/vault", libraryPath:
		return true
	default:
		return false
	}
}

func timeoutForSyncPath(path string) time.Duration {
	switch path {
	case "/v1/unified/hello":
		return 15 * time.Second
	case "/v1/unified/vault":
		return 35 * time.Second
	default:
		return 138 * time.Second
	}
}

// Only forward sealed library packets. Never repoint the file browser's persistent proxy.
func relayLibrary(w http.ResponseWriter, r *http.Request, target string, dial func(context.Context, string, string) (net.Conn, error)) {
	if r.Method != http.MethodPost || r.ContentLength < 1 || r.ContentLength > maxPacket {
		http.Error(w, "invalid packet", http.StatusBadRequest)
		return
	}
	ctx, cancel := context.WithTimeout(r.Context(), 138*time.Second)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, "http://"+target+libraryPath, r.Body)
	if err != nil {
		http.Error(w, "invalid request", 400)
		return
	}
	req.ContentLength = r.ContentLength
	tr := &http.Transport{DialContext: dial, DisableKeepAlives: true, DisableCompression: true}
	resp, err := tr.RoundTrip(req)
	if err != nil {
		http.Error(w, "peer unavailable", 502)
		return
	}
	defer resp.Body.Close()
	data, err := io.ReadAll(io.LimitReader(resp.Body, maxPacket+1))
	if err != nil || len(data) > maxPacket {
		http.Error(w, "invalid response", 502)
		return
	}
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(resp.StatusCode)
	_, _ = w.Write(data)
}

func relayUnifiedHTTP(
	w http.ResponseWriter,
	r *http.Request,
	target string,
	path string,
	injectHeaders map[string]string,
	dial func(context.Context, string, string) (net.Conn, error),
) {
	if !isAllowedUnifiedPath(path) {
		http.Error(w, "forbidden path", http.StatusForbidden)
		return
	}
	method := r.Method
	if path == "/v1/unified/hello" {
		if method != http.MethodGet && method != http.MethodPost {
			http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
			return
		}
	} else if method != http.MethodPost {
		http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
		return
	}
	if r.ContentLength > maxUnifiedPacket {
		http.Error(w, "packet too large", http.StatusRequestEntityTooLarge)
		return
	}
	var body io.Reader
	if method == http.MethodPost && r.Body != nil {
		body = io.LimitReader(r.Body, maxUnifiedPacket+1)
	}
	ctx, cancel := context.WithTimeout(r.Context(), timeoutForSyncPath(path))
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, method, "http://"+target+path, body)
	if err != nil {
		http.Error(w, "invalid request", http.StatusBadRequest)
		return
	}
	if method == http.MethodPost && r.ContentLength >= 0 {
		req.ContentLength = r.ContentLength
	}
	if ct := r.Header.Get("Content-Type"); ct != "" {
		req.Header.Set("Content-Type", ct)
	}
	// Strip any client-supplied internal headers before injecting verified peer identity.
	req.Header.Del(headerTsSecret)
	req.Header.Del(headerTsPeerHost)
	req.Header.Del(headerTsPeerOS)
	req.Header.Del(headerTsPeerIP)
	for k, v := range injectHeaders {
		if v != "" {
			req.Header.Set(k, v)
		}
	}
	tr := &http.Transport{DialContext: dial, DisableKeepAlives: true, DisableCompression: true}
	resp, err := tr.RoundTrip(req)
	if err != nil {
		http.Error(w, "peer unavailable", http.StatusBadGateway)
		return
	}
	defer resp.Body.Close()
	data, err := io.ReadAll(io.LimitReader(resp.Body, maxUnifiedPacket+1))
	if err != nil || len(data) > maxUnifiedPacket {
		http.Error(w, "invalid response", http.StatusBadGateway)
		return
	}
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(resp.StatusCode)
	_, _ = w.Write(data)
}

func (b *Bridge) verifyPeerSameAccount(ctx context.Context, srv *tsnet.Server, remoteAddr string) (*verifiedPeer, error) {
	if srv == nil {
		return nil, errors.New("tailscale unavailable")
	}
	lc, err := srv.LocalClient()
	if err != nil {
		return nil, err
	}
	checkCtx, cancel := context.WithTimeout(ctx, 6*time.Second)
	defer cancel()
	st, err := lc.StatusWithoutPeers(checkCtx)
	if err != nil || st == nil || st.Self == nil || st.Self.UserID == 0 {
		return nil, errors.New("self identity unavailable")
	}
	who, err := lc.WhoIs(checkCtx, remoteAddr)
	if err != nil || who == nil || who.Node == nil || who.UserProfile == nil {
		return nil, errors.New("peer identity unavailable")
	}
	if !isSameTailscaleAccount(st.Self.UserID, who.UserProfile.ID, who.Node.Sharer, len(who.Node.Tags) > 0) {
		return nil, errors.New("peer belongs to a different account")
	}
	peerIP := remoteAddr
	if host, _, splitErr := net.SplitHostPort(remoteAddr); splitErr == nil && host != "" {
		peerIP = host
	}
	peerHost := strings.TrimSpace(who.Node.ComputedName)
	if peerHost == "" && who.Node.Hostinfo.Valid() {
		peerHost = strings.TrimSpace(who.Node.Hostinfo.Hostname())
	}
	peerOS := ""
	if who.Node.Hostinfo.Valid() {
		peerOS = strings.TrimSpace(who.Node.Hostinfo.OS())
	}
	return &verifiedPeer{
		Host: peerHost,
		OS:   peerOS,
		IP:   peerIP,
	}, nil
}

func (b *Bridge) closeSyncListeners() {
	b.libraryMu.Lock()
	defer b.libraryMu.Unlock()
	if b.libraryListener != nil {
		_ = b.libraryListener.Close()
		b.libraryListener = nil
		b.libraryListenPort = 0
	}
	if b.filesListener != nil {
		_ = b.filesListener.Close()
		b.filesListener = nil
		b.filesListenPort = 0
	}
}

func (b *Bridge) reapplySyncListenersAsync() {
	b.libraryMu.Lock()
	syncPort := b.syncHostPort
	filesPort := b.filesHostPort
	secret := b.syncHostSecret
	b.libraryMu.Unlock()
	if syncPort == 0 && filesPort == 0 {
		return
	}
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	_ = b.configureSyncListeners(ctx, syncPort, filesPort, secret)
}

func (b *Bridge) configureSyncListeners(ctx context.Context, syncPort, filesPort int, secret string) error {
	b.libraryMu.Lock()
	b.syncHostPort = syncPort
	b.filesHostPort = filesPort
	if strings.TrimSpace(secret) != "" {
		b.syncHostSecret = strings.TrimSpace(secret)
	}
	activeSecret := b.syncHostSecret
	b.libraryMu.Unlock()

	srv, err := b.waitRunningServer(ctx)
	if err != nil {
		// 尚未完成登录或刚启动时先记住期望端口，待 watchIPNBus 进入 Running 后自动拉起。
		return err
	}

	b.libraryMu.Lock()
	defer b.libraryMu.Unlock()

	// 1. 统一同步 & 书影音加密通道监听 (:5245)
	if syncPort == 0 {
		if b.libraryListener != nil {
			_ = b.libraryListener.Close()
			b.libraryListener = nil
			b.libraryListenPort = 0
		}
	} else if b.libraryListener == nil || b.libraryListenPort != syncPort {
		if b.libraryListener != nil {
			_ = b.libraryListener.Close()
			b.libraryListener = nil
			b.libraryListenPort = 0
		}
		ln, listenErr := srv.Listen("tcp", fmt.Sprintf(":%d", syncPort))
		if listenErr != nil {
			return listenErr
		}
		b.libraryListener = ln
		b.libraryListenPort = syncPort
		mux := http.NewServeMux()
		dialer := &net.Dialer{Timeout: 4 * time.Second}
		target := fmt.Sprintf("127.0.0.1:%d", syncPort)
		mux.HandleFunc(libraryPath, func(w http.ResponseWriter, r *http.Request) {
			relayLibrary(w, r, target, dialer.DialContext)
		})
		for _, unifiedPath := range []string{"/v1/unified/hello", "/v1/unified/library", "/v1/unified/vault"} {
			p := unifiedPath
			mux.HandleFunc(p, func(w http.ResponseWriter, r *http.Request) {
				b.libraryMu.Lock()
				curSecret := b.syncHostSecret
				b.libraryMu.Unlock()
				if curSecret == "" {
					http.Error(w, "unified sync disabled", http.StatusForbidden)
					return
				}
				peer, vErr := b.verifyPeerSameAccount(r.Context(), srv, r.RemoteAddr)
				if vErr != nil {
					http.Error(w, "forbidden peer", http.StatusForbidden)
					return
				}
				relayUnifiedHTTP(w, r, target, p, map[string]string{
					headerTsSecret:   curSecret,
					headerTsPeerHost: peer.Host,
					headerTsPeerOS:   peer.OS,
					headerTsPeerIP:   peer.IP,
				}, dialer.DialContext)
			})
		}
		server := &http.Server{
			Handler:           mux,
			ReadHeaderTimeout: 10 * time.Second,
			IdleTimeout:       60 * time.Second,
			MaxHeaderBytes:    32768,
		}
		server.SetKeepAlivesEnabled(false)
		go func() { _ = server.Serve(ln) }()
	}

	// 2. 电脑 OpenList 文件访问监听 (:5244)，仅放行同一 Tailscale 账号设备
	if filesPort == 0 {
		if b.filesListener != nil {
			_ = b.filesListener.Close()
			b.filesListener = nil
			b.filesListenPort = 0
		}
	} else if b.filesListener == nil || b.filesListenPort != filesPort {
		if b.filesListener != nil {
			_ = b.filesListener.Close()
			b.filesListener = nil
			b.filesListenPort = 0
		}
		fln, fErr := srv.Listen("tcp", fmt.Sprintf(":%d", filesPort))
		if fErr != nil {
			return fErr
		}
		b.filesListener = fln
		b.filesListenPort = filesPort
		localAddr := fmt.Sprintf("127.0.0.1:%d", filesPort)
		go func(listener net.Listener, s *tsnet.Server, dst string) {
			for {
				conn, aErr := listener.Accept()
				if aErr != nil {
					return
				}
				go func(c net.Conn) {
					defer c.Close()
					ctxCheck, cancelCheck := context.WithTimeout(context.Background(), 4*time.Second)
					_, vErr := b.verifyPeerSameAccount(ctxCheck, s, c.RemoteAddr().String())
					cancelCheck()
					if vErr != nil {
						return
					}
					localConn, dErr := net.DialTimeout("tcp", dst, 5*time.Second)
					if dErr != nil {
						return
					}
					defer localConn.Close()
					b.pipeBidirectional(c, localConn)
				}(conn)
			}
		}(fln, srv, localAddr)
	}
	_ = activeSecret
	return nil
}

func (b *Bridge) syncHost(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPost {
		http.Error(w, "POST required", http.StatusMethodNotAllowed)
		return
	}
	var req syncHostReq
	if err := json.NewDecoder(io.LimitReader(r.Body, 4096)).Decode(&req); err != nil {
		http.Error(w, "invalid json", http.StatusBadRequest)
		return
	}
	if (req.SyncPort != 0 && (req.SyncPort < 1024 || req.SyncPort > 65535)) ||
		(req.FilesPort != 0 && (req.FilesPort < 1024 || req.FilesPort > 65535)) {
		http.Error(w, "invalid port", http.StatusBadRequest)
		return
	}
	if err := b.configureSyncListeners(r.Context(), req.SyncPort, req.FilesPort, req.Secret); err != nil {
		// 即使当前尚未 Running 也返回 202，表示参数已登记并在上线后自动监听
		writeJSON(w, http.StatusAccepted, map[string]any{
			"ok":      false,
			"pending": true,
			"error":   err.Error(),
		})
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{
		"ok":         true,
		"sync_port":  req.SyncPort,
		"files_port": req.FilesPort,
	})
}

func (b *Bridge) syncForward(w http.ResponseWriter, r *http.Request) {
	addr, err := netip.ParseAddrPort(r.URL.Query().Get("peer"))
	path := r.URL.Query().Get("path")
	if err != nil || !netip.MustParsePrefix("100.64.0.0/10").Contains(addr.Addr()) || addr.Port() < 1024 {
		http.Error(w, "invalid peer", http.StatusBadRequest)
		return
	}
	if !isAllowedUnifiedPath(path) {
		http.Error(w, "forbidden path", http.StatusForbidden)
		return
	}
	srv, err := b.waitRunningServer(r.Context())
	if err != nil {
		http.Error(w, "not connected", http.StatusServiceUnavailable)
		return
	}
	relayUnifiedHTTP(w, r, addr.String(), path, nil, srv.Dial)
}

func (b *Bridge) libraryForward(w http.ResponseWriter, r *http.Request) {
	addr, err := netip.ParseAddrPort(r.URL.Query().Get("peer"))
	if r.Method != http.MethodPost || err != nil || !netip.MustParsePrefix("100.64.0.0/10").Contains(addr.Addr()) || addr.Port() < 1024 {
		http.Error(w, "invalid peer", 400)
		return
	}
	srv, err := b.waitRunningServer(r.Context())
	if err != nil {
		http.Error(w, "not connected", 503)
		return
	}
	relayLibrary(w, r, addr.String(), srv.Dial)
}

func (b *Bridge) libraryHost(w http.ResponseWriter, r *http.Request) {
	port, err := strconv.ParseUint(r.URL.Query().Get("port"), 10, 16)
	if r.Method != http.MethodPost || err != nil || (port > 0 && port < 1024) {
		http.Error(w, "invalid port", 400)
		return
	}
	b.libraryMu.Lock()
	filesPort := b.filesHostPort
	secret := b.syncHostSecret
	b.libraryMu.Unlock()
	if err := b.configureSyncListeners(r.Context(), int(port), filesPort, secret); err != nil {
		http.Error(w, "listener unavailable", 503)
		return
	}
	w.WriteHeader(204)
}
