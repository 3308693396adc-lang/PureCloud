package main

import (
	"bytes"
	"context"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

func TestLibraryRelayKeepsFileTunnelAndPacket(t *testing.T) {
	seen := make(chan string, 1)
	remote := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		seen <- r.Method + " " + r.URL.Path + " " + string(body) + " " + r.Header.Get("X-Test")
		w.WriteHeader(200)
		_, _ = w.Write([]byte(`{"reply":"sealed"}`))
	}))
	defer remote.Close()
	incoming := httptest.NewRequest("POST", "/library/forward", bytes.NewBufferString("packet"))
	incoming.Header.Set("X-Test", "local")
	result := httptest.NewRecorder()
	relayLibrary(result, incoming, "100.64.1.2:5245", func(ctx context.Context, network, addr string) (net.Conn, error) {
		if addr != "100.64.1.2:5245" {
			t.Errorf("wrong destination %s", addr)
		}
		return (&net.Dialer{}).DialContext(ctx, network, strings.TrimPrefix(remote.URL, "http://"))
	})
	if result.Code != 200 || result.Body.String() != `{"reply":"sealed"}` {
		t.Fatalf("bad reply %d %q", result.Code, result.Body.String())
	}
	if request := <-seen; request != "POST /v1/library/exchange packet " {
		t.Fatalf("wrong request %q", request)
	}
	b := Bridge{targetHost: "100.64.1.8", targetPort: 5244}
	for _, address := range []string{"localhost:5244", "8.8.8.8:2255", "100.64.1.2:80"} {
		rr := httptest.NewRecorder()
		b.libraryForward(rr, httptest.NewRequest("POST", "/library/forward?peer="+address, nil))
		if rr.Code != 400 || rr.Body.String() != "invalid peer\n" {
			t.Fatalf("unexpected peer result %d", rr.Code)
		}
	}
	if b.targetHost != "100.64.1.8" || b.targetPort != 5244 {
		t.Fatal("file route changed")
	}
}

func TestPCBug026DefaultHostnameMigratesLegacyCloudglass(t *testing.T) {
	if got := defaultNodeHostnameForOS("android"); got != "purecloud-mobile" {
		t.Fatalf("expected android hostname purecloud-mobile, got %q", got)
	}
	if got := defaultNodeHostnameForOS("windows"); got != "purecloud-desktop" {
		t.Fatalf("expected desktop hostname purecloud-desktop, got %q", got)
	}
	expected := defaultNodeHostname()
	for _, legacy := range []string{"", "  ", "cloudglass-mobile", "CloudGlass-Mobile", "cloudglass-desktop"} {
		if got := sanitizeHostname(legacy); got != expected {
			t.Fatalf("sanitizeHostname(%q) = %q, want %q", legacy, got, expected)
		}
	}
	if got := sanitizeHostname("My PureCloud PC"); got != "my-purecloud-pc" {
		t.Fatalf("expected sanitized custom hostname, got %q", got)
	}
}

func TestPCBug026SameAccountVerification(t *testing.T) {
	if !isSameTailscaleAccount(101, 101, 0, false) {
		t.Fatal("same user without tags/sharer must be allowed")
	}
	if isSameTailscaleAccount(101, 202, 0, false) {
		t.Fatal("different user must be rejected")
	}
	if isSameTailscaleAccount(101, 101, 0, true) {
		t.Fatal("tagged node must be rejected")
	}
	if isSameTailscaleAccount(101, 101, 999, false) {
		t.Fatal("externally shared node must be rejected")
	}
	if isSameTailscaleAccount(0, 0, 0, false) || isSameTailscaleAccount(101, 0, 0, false) {
		t.Fatal("zero user ID must be rejected")
	}
}

func TestPCBug026UnifiedRelayStripsSpoofedHeadersAndEnforcesAllowlist(t *testing.T) {
	seen := make(chan map[string]string, 1)
	local := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		seen <- map[string]string{
			"method": r.Method,
			"path":   r.URL.Path,
			"body":   string(body),
			"secret": r.Header.Get(headerTsSecret),
			"host":   r.Header.Get(headerTsPeerHost),
			"ip":     r.Header.Get(headerTsPeerIP),
		}
		w.WriteHeader(http.StatusOK)
		_, _ = w.Write([]byte(`{"ok":true}`))
	}))
	defer local.Close()

	req := httptest.NewRequest(http.MethodPost, "/v1/unified/library", bytes.NewBufferString(`{"kind":"ping"}`))
	req.Header.Set(headerTsSecret, "spoofed-secret")
	req.Header.Set(headerTsPeerHost, "evil-host")
	rr := httptest.NewRecorder()
	relayUnifiedHTTP(rr, req, "127.0.0.1:5245", "/v1/unified/library", map[string]string{
		headerTsSecret:   "verified-local-secret",
		headerTsPeerHost: "purecloud-mobile",
		headerTsPeerIP:   "100.99.188.6",
	}, func(ctx context.Context, network, addr string) (net.Conn, error) {
		return (&net.Dialer{}).DialContext(ctx, network, strings.TrimPrefix(local.URL, "http://"))
	})
	if rr.Code != http.StatusOK || rr.Body.String() != `{"ok":true}` {
		t.Fatalf("unexpected relay reply: %d %q", rr.Code, rr.Body.String())
	}
	got := <-seen
	if got["secret"] != "verified-local-secret" || got["host"] != "purecloud-mobile" || got["ip"] != "100.99.188.6" {
		t.Fatalf("verified headers not enforced: %+v", got)
	}

	// Non-allowlisted path must be rejected before dialing.
	rrBlocked := httptest.NewRecorder()
	relayUnifiedHTTP(rrBlocked, httptest.NewRequest(http.MethodGet, "/v1/fs/file", nil), "127.0.0.1:5245", "/v1/fs/file", nil, func(ctx context.Context, network, addr string) (net.Conn, error) {
		t.Fatal("must not dial forbidden path")
		return nil, nil
	})
	if rrBlocked.Code != http.StatusForbidden {
		t.Fatalf("expected 403 for forbidden path, got %d", rrBlocked.Code)
	}

	b := Bridge{}
	rrInvalidPeer := httptest.NewRecorder()
	b.syncForward(rrInvalidPeer, httptest.NewRequest(http.MethodGet, "/sync/forward?peer=192.168.1.2:5245&path=/v1/unified/hello", nil))
	if rrInvalidPeer.Code != http.StatusBadRequest {
		t.Fatalf("expected 400 for non-tailnet peer, got %d", rrInvalidPeer.Code)
	}
	rrInvalidPath := httptest.NewRecorder()
	b.syncForward(rrInvalidPath, httptest.NewRequest(http.MethodGet, "/sync/forward?peer=100.64.1.2:5245&path=/v1/fs/list", nil))
	if rrInvalidPath.Code != http.StatusForbidden {
		t.Fatalf("expected 403 for forbidden syncForward path, got %d", rrInvalidPath.Code)
	}
}

func TestPCBug027PureNoteBridgeRoutesRemovedFromUnifiedRelay(t *testing.T) {
	seen := make(chan map[string]string, 2)
	local := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		seen <- map[string]string{
			"method": r.Method,
			"path":   r.URL.Path,
			"body":   string(body),
			"secret": r.Header.Get(headerTsSecret),
			"host":   r.Header.Get(headerTsPeerHost),
			"os":     r.Header.Get(headerTsPeerOS),
			"ip":     r.Header.Get(headerTsPeerIP),
		}
		w.Header().Set("Content-Type", "application/json")
		w.WriteHeader(http.StatusOK)
		_, _ = w.Write([]byte(`{"ok":true,"mode":"purecloud-unified"}`))
	}))
	defer local.Close()

	dialLocal := func(ctx context.Context, network, addr string) (net.Conn, error) {
		return (&net.Dialer{}).DialContext(ctx, network, strings.TrimPrefix(local.URL, "http://"))
	}
	trustedHeaders := map[string]string{
		headerTsSecret:   "ephemeral-secret-256",
		headerTsPeerHost: "purecloud-mobile",
		headerTsPeerOS:   "android",
		headerTsPeerIP:   "100.100.1.8",
	}

	// 1. PureCloud 自身两端同步路由仍然完整可用且强制替换伪造头
	reqHello := httptest.NewRequest(http.MethodGet, "/v1/unified/hello", nil)
	reqHello.Header.Set(headerTsSecret, "attacker-spoof")
	reqHello.Header.Set(headerTsPeerHost, "attacker")
	rrHello := httptest.NewRecorder()
	relayUnifiedHTTP(rrHello, reqHello, "127.0.0.1:5245", "/v1/unified/hello", trustedHeaders, dialLocal)
	if rrHello.Code != http.StatusOK || !strings.Contains(rrHello.Body.String(), `"ok":true`) {
		t.Fatalf("unexpected hello response: %d %q", rrHello.Code, rrHello.Body.String())
	}
	gotHello := <-seen
	if gotHello["path"] != "/v1/unified/hello" {
		t.Fatalf("unexpected hello path: %+v", gotHello)
	}
	if gotHello["secret"] != "ephemeral-secret-256" || gotHello["host"] != "purecloud-mobile" {
		t.Fatalf("spoofed headers not replaced: %+v", gotHello)
	}

	reqVault := httptest.NewRequest(http.MethodPost, "/v1/unified/vault", bytes.NewBufferString(`{"push_vault":null}`))
	rrVault := httptest.NewRecorder()
	relayUnifiedHTTP(rrVault, reqVault, "127.0.0.1:5245", "/v1/unified/vault", trustedHeaders, dialLocal)
	if rrVault.Code != http.StatusOK {
		t.Fatalf("unexpected vault response: %d %q", rrVault.Code, rrVault.Body.String())
	}
	gotVault := <-seen
	if gotVault["method"] != http.MethodPost || gotVault["body"] != `{"push_vault":null}` {
		t.Fatalf("vault payload mismatch: %+v", gotVault)
	}

	// 2. 仅允许 PureCloud 自身 4 条统一同步路由
	for _, allowed := range []string{"/v1/unified/hello", "/v1/unified/library", "/v1/unified/vault", libraryPath} {
		if !isAllowedUnifiedPath(allowed) {
			t.Fatalf("expected allowed PureCloud unified path: %s", allowed)
		}
	}

	// 3. 原 PureNote 同步与网盘桥接路径必须彻底拒绝（禁止拨号）
	for _, blocked := range []string{
		"/v1/health",
		"/v1/sync/watch",
		"/v1/sync/notify",
		"/v1/sync/select-root",
		"/v1/fs/list",
		"/v1/fs/file",
		"/v1/fs/mkdir",
		"/api/admin/storage/list",
		"/",
	} {
		if isAllowedUnifiedPath(blocked) {
			t.Fatalf("PureNote or bridge path must not be allowed: %s", blocked)
		}
		rrBlocked := httptest.NewRecorder()
		relayUnifiedHTTP(rrBlocked, httptest.NewRequest(http.MethodGet, blocked, nil), "127.0.0.1:5245", blocked, trustedHeaders, func(ctx context.Context, network, addr string) (net.Conn, error) {
			t.Fatalf("must not dial blocked path %s", blocked)
			return nil, nil
		})
		if rrBlocked.Code != http.StatusForbidden {
			t.Fatalf("expected 403 for blocked path %s, got %d", blocked, rrBlocked.Code)
		}
	}
}
