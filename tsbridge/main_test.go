package main

import (
	"context"
	"flag"
	"io"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

// Run the real entry point in a child so flag parsing and os.Exit are observable.
// An invalid control port keeps even the old implementation from serving traffic.
func TestNativeBridgeEntry(t *testing.T) {
	if args := flag.Args(); len(args) > 0 && args[0] == "bridge-entry-child" {
		os.Args = append([]string{"tsbridge"}, args[1:]...)
		flag.CommandLine = flag.NewFlagSet("tsbridge", flag.ExitOnError)
		main()
		return
	}

	for _, tc := range []struct {
		name string
		env  string
		args []string
	}{
		{"admission_only", "WP00A_ADMISSION_SHA256=test-only", nil},
		{"empty_mode", "PURECLOUD_SANDBOX_MODE=", nil},
		{"enabled_mode", "PURECLOUD_SANDBOX_MODE=1", nil},
		{"disabled_value", "purecloud_sandbox_mode=0", nil},
		{"partial_port", "PURECLOUD_SANDBOX_TS_PROXY_PORT= ", nil},
		{"single_instance", "purecloud_single_instance_port=0", nil},
		{"profile", "CURRENT_WINDOWS_PROFILE=", nil},
		{"artifact", "WP00A_EXPERIMENT_ENTRY=0", nil},
		{"future_setting", "Wp00a_Future=", nil},
		{"unknown_sandbox", "PURECLOUD_SANDBOX_UNKNOWN=1", nil},
		{"sandbox_flag", "", []string{"--wp00a-sandbox"}},
		{"after_help", "", []string{"--help", "--wp00a-sandbox"}},
		{"after_positional", "", []string{"unused", "--wp00a-sandbox"}},
		{"after_separator", "", []string{"--", "--Wp00A-SANDBOX"}},
		{"malformed_flag", "", []string{"-wp00a-sandbox=false"}},
		{"conflict", "WP00A_ADMISSION_SHA256=", []string{"--wp00a-normal"}},
		{"before_help", "PURECLOUD_SANDBOX_DIR=test-only", []string{"--help"}},
		{"ordinary_help", "WP00AUX=unrelated", []string{"--hostname=wp00a", "--help"}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			state := filepath.Join(t.TempDir(), "state")
			ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
			defer cancel()
			args := []string{"-test.run=^TestNativeBridgeEntry$", "bridge-entry-child",
				"--state-dir=" + state, "--auto-start=false", "--control-port=-1", "--proxy-port=0"}
			cmd := exec.CommandContext(ctx, os.Args[0], append(args, tc.args...)...)
			cmd.Env = []string{}
			if tc.env != "" {
				cmd.Env = append(cmd.Env, tc.env)
			}
			out, err := cmd.CombinedOutput()
			if ctx.Err() != nil {
				t.Fatal(ctx.Err())
			}
			if _, statErr := os.Lstat(state); !os.IsNotExist(statErr) {
				t.Fatalf("state directory was created or inaccessible before refusal: %v", statErr)
			}
			if tc.name == "ordinary_help" {
				if err != nil || !strings.Contains(string(out), "Usage of tsbridge:") {
					t.Fatalf("ordinary help failed: %v, %q", err, out)
				}
				return
			}
			exit, ok := err.(*exec.ExitError)
			if !ok || exit.ExitCode() != 2 || string(out) != "tsbridge: WP-00A experiments are disabled\n" {
				t.Fatalf("expected early refusal without disclosing inputs, got %v, %q", err, out)
			}
		})
	}
}

func TestBuildAndroidSafeInterfacesFromSnapshot(t *testing.T) {
	dir := t.TempDir()
	snapPath := filepath.Join(dir, "android_net_ifaces.json")
	sample := `{
		"updated_at_ms": 1795609900000,
		"default_interface": "rmnet_data0",
		"interfaces": [
			{"name": "rmnet_data0", "index": 12, "mtu": 1400, "up": true, "loopback": false, "addrs": ["10.128.45.9/24", "fe80::1%rmnet_data0/64"]},
			{"name": "tun0", "index": 20, "mtu": 1500, "up": true, "loopback": false, "addrs": ["172.19.0.1/30"]}
		]
	}`
	if err := os.WriteFile(snapPath, []byte(sample), 0o600); err != nil {
		t.Fatalf("write snapshot: %v", err)
	}

	ifaces, defIf := buildAndroidSafeInterfaces(snapPath)
	if defIf != "rmnet_data0" {
		t.Fatalf("expected default interface rmnet_data0, got %q", defIf)
	}
	if len(ifaces) < 2 {
		t.Fatalf("expected >= 2 interfaces, got %d", len(ifaces))
	}

	foundRmnet := false
	foundLoopback := false
	for _, iface := range ifaces {
		if iface.AltAddrs == nil {
			t.Fatalf("interface %s has nil AltAddrs (would fall back to netlinkrib!)", iface.Name)
		}
		addrs, err := iface.Addrs()
		if err != nil {
			t.Fatalf("iface %s Addrs() failed: %v", iface.Name, err)
		}
		if iface.Name == "rmnet_data0" {
			foundRmnet = true
			hasHostIP := false
			for _, a := range addrs {
				if ipNet, ok := a.(*net.IPNet); ok && ipNet.IP.String() == "10.128.45.9" {
					hasHostIP = true
				}
			}
			if !hasHostIP {
				t.Fatalf("rmnet_data0 did not preserve host IP 10.128.45.9, got %v", addrs)
			}
		}
		if iface.Name == "lo" {
			foundLoopback = true
		}
	}
	if !foundRmnet {
		t.Fatalf("missing rmnet_data0 in result")
	}
	if !foundLoopback {
		t.Fatalf("missing auto-injected loopback interface")
	}
}

func TestBuildAndroidSafeInterfacesWithoutSnapshot(t *testing.T) {
	ifaces, _ := buildAndroidSafeInterfaces(filepath.Join(t.TempDir(), "missing.json"))
	if len(ifaces) == 0 {
		t.Fatalf("expected fallback interfaces when snapshot is missing")
	}
	for _, iface := range ifaces {
		if iface.AltAddrs == nil {
			t.Fatalf("interface %s has nil AltAddrs", iface.Name)
		}
	}
}

func TestPrioritizeLanCandidatesSameSubnetFirst(t *testing.T) {
	_, hotNet, _ := net.ParseCIDR("172.31.24.0/21")
	raw := []string{
		"172.17.0.1:41641",
		"192.168.56.1:41641",
		"10.0.75.1:41641",
		"192.168.137.1:41641",
		"198.18.0.1:41641",
		"172.31.30.163:41641",
	}
	got := prioritizeLanCandidates(raw, []*net.IPNet{hotNet})
	if len(got) != 5 {
		t.Fatalf("expected 5 private LAN candidates (excluding 198.18.0.1), got %v", got)
	}
	if got[0] != "172.31.30.163" {
		t.Fatalf("expected same-subnet hotspot IP 172.31.30.163 first, got %v", got)
	}
	if got[len(got)-1] != "172.17.0.1" {
		t.Fatalf("expected docker bridge 172.17.0.1 last, got %v", got)
	}
}

func TestPipeBidirectionalUnblocksWhenClientCancels(t *testing.T) {
	b := newBridge(t.TempDir(), "test-node", 0, 0, "", 5244)
	clientSide, proxyLocal := net.Pipe()
	proxyRemote, serverSide := net.Pipe()
	defer serverSide.Close()

	done := make(chan struct{})
	go func() {
		b.pipeBidirectional(proxyLocal, proxyRemote)
		close(done)
	}()

	// 模拟服务端持续推送响应流，客户端中途直接取消关闭连接
	go func() {
		chunk := make([]byte, 32*1024)
		for i := 0; i < 16; i++ {
			if _, err := serverSide.Write(chunk); err != nil {
				return
			}
		}
	}()

	buf := make([]byte, 4096)
	_, _ = io.ReadAtLeast(clientSide, buf, 1)
	_ = clientSide.Close()

	select {
	case <-done:
	case <-time.After(1500 * time.Millisecond):
		t.Fatal("pipeBidirectional hung after client closed connection")
	}
}
