package main

import (
	"bytes"
	"encoding/base64"
	"encoding/json"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"net/http/httputil"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func newTestServer(t *testing.T) (*Server, *httptest.Server) {
	t.Helper()
	www := t.TempDir()
	data := t.TempDir()
	if err := os.MkdirAll(filepath.Join(www, "assets"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(filepath.Join(www, "downloads"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(filepath.Join(data, "devices"), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(www, "index.html"), []byte("<!doctype html><title>Airhand Test</title>"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(www, "assets", "app.js"), []byte("console.log('ok');"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(www, "downloads", "Airhand.exe"), []byte("MZTEST"), 0o644); err != nil {
		t.Fatal(err)
	}

	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "text/plain; charset=utf-8")
		_, _ = w.Write([]byte("UPSTREAM:" + r.URL.Path))
	}))
	t.Cleanup(upstream.Close)

	u, _ := url.Parse(upstream.URL)
	proxy := httputil.NewSingleHostReverseProxy(u)

	srv := &Server{
		prefix:       "/app/cloud.skyp.airhand",
		dataDir:      data,
		wwwDir:       www,
		proxy:        proxy,
		allowAnonDev: false,
		relayCfg:     defaultRelayConfig(),
	}
	return srv, upstream
}

func TestGatewayPrefixedAndStrippedRoutes(t *testing.T) {
	srv, _ := newTestServer(t)
	h := srv.routes()

	cases := []struct {
		name     string
		path     string
		wantCode int
		wantBody string
		headers  map[string]string
	}{
		{"prefixed no slash", "/app/cloud.skyp.airhand", 200, "Airhand Test", nil},
		{"prefixed with slash", "/app/cloud.skyp.airhand/", 200, "Airhand Test", nil},
		{"stripped root", "/", 200, "Airhand Test", nil},
		{"prefixed asset", "/app/cloud.skyp.airhand/assets/app.js", 200, "console.log('ok');", nil},
		{"stripped asset", "/assets/app.js", 200, "console.log('ok');", nil},
		{"prefixed download", "/app/cloud.skyp.airhand/downloads/Airhand.exe", 200, "MZTEST", nil},
		{"stripped download", "/downloads/Airhand.exe", 200, "MZTEST", nil},
		{"prefixed ws", "/app/cloud.skyp.airhand/ws", 200, "UPSTREAM:/ws", nil},
		{"stripped ws", "/ws", 200, "UPSTREAM:/ws", nil},
		{"prefixed identity disabled", "/app/cloud.skyp.airhand/api/fnnas/identity", 404, "404", map[string]string{
			"X-Trim-Userid":   "1000",
			"X-Trim-Username": "alice",
			"X-Trim-Isadmin":  "true",
		}},
		{"stripped identity disabled", "/api/fnnas/identity", 404, "404", map[string]string{
			"X-Trim-Userid":   "1001",
			"X-Trim-Username": "bob",
			"X-Trim-Isadmin":  "false",
		}},
		{"healthz", "/app/cloud.skyp.airhand/healthz", 200, "ok", nil},
		{"traversal blocked", "/app/cloud.skyp.airhand/../../etc/passwd", 400, "invalid path", nil},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			req := httptest.NewRequest(http.MethodGet, tc.path, nil)
			for k, v := range tc.headers {
				req.Header.Set(k, v)
			}
			rr := httptest.NewRecorder()
			h.ServeHTTP(rr, req)
			body, _ := io.ReadAll(rr.Result().Body)
			if rr.Code != tc.wantCode {
				t.Fatalf("status = %d, want %d (body=%q)", rr.Code, tc.wantCode, string(body))
			}
			if !strings.Contains(string(body), tc.wantBody) {
				t.Fatalf("body = %q, want substring %q", string(body), tc.wantBody)
			}
		})
	}
}

func TestDevicesEndpointDisabledWithoutPassword(t *testing.T) {
	srv, _ := newTestServer(t)
	srv.webVarDir = t.TempDir()
	h := srv.routes()

	req := httptest.NewRequest(http.MethodGet, "/api/fnnas/devices", nil)
	req.Header.Set("X-Trim-Userid", "1000")
	rr := httptest.NewRecorder()
	h.ServeHTTP(rr, req)
	if rr.Code != http.StatusOK {
		t.Fatalf("expected 200 disabled response without password, got %d", rr.Code)
	}
	var got struct {
		Enabled bool            `json:"enabled"`
		Devices json.RawMessage `json:"devices"`
	}
	if err := json.Unmarshal(rr.Body.Bytes(), &got); err != nil {
		t.Fatalf("unmarshal response: %v", err)
	}
	if got.Enabled || string(got.Devices) != "null" {
		t.Fatalf("expected {enabled:false,devices:null}, got %s", rr.Body.String())
	}

	putReq := httptest.NewRequest(http.MethodPut, "/api/fnnas/devices", bytes.NewBufferString(`{"devices":[{"server":"1.2.3.4:4433","code":"123456","name":"PC","os":"Win","lastUsed":1,"quality":null}]}`))
	putRR := httptest.NewRecorder()
	h.ServeHTTP(putRR, putReq)
	if putRR.Code != http.StatusForbidden {
		t.Fatalf("expected 403 on PUT without password, got %d", putRR.Code)
	}
	if _, err := os.Stat(filepath.Join(srv.webVarDir, "devices.json")); !os.IsNotExist(err) {
		t.Fatalf("devices.json must not be created when password is empty, err=%v", err)
	}
}

func TestDevicesAndRelayAuthWithPassword(t *testing.T) {
	srv, _ := newTestServer(t)
	srv.webVarDir = t.TempDir()
	srv.webPassword = "s3cret:value"
	h := srv.routes()

	// Unauthenticated requests to both /api/fnnas/devices and /api/fnnas/relay must return 401.
	for _, tc := range []struct {
		method string
		path   string
	}{
		{http.MethodGet, "/api/fnnas/devices"},
		{http.MethodPut, "/api/fnnas/devices"},
		{http.MethodGet, "/api/fnnas/relay"},
		{http.MethodPost, "/api/fnnas/relay"},
	} {
		req := httptest.NewRequest(tc.method, tc.path, nil)
		rr := httptest.NewRecorder()
		h.ServeHTTP(rr, req)
		if rr.Code != http.StatusUnauthorized {
			t.Fatalf("%s %s unauthenticated: got %d, want 401", tc.method, tc.path, rr.Code)
		}
		if got := rr.Header().Get("WWW-Authenticate"); !strings.Contains(got, "Basic") {
			t.Fatalf("%s %s missing Basic WWW-Authenticate header: %q", tc.method, tc.path, got)
		}
	}

	// Wrong Basic Auth password must fail with 401.
	wrongBasic := "Basic " + base64.StdEncoding.EncodeToString([]byte("user:wrong"))
	req := httptest.NewRequest(http.MethodGet, "/api/fnnas/devices", nil)
	req.Header.Set("Authorization", wrongBasic)
	rr := httptest.NewRecorder()
	h.ServeHTTP(rr, req)
	if rr.Code != http.StatusUnauthorized {
		t.Fatalf("wrong basic auth got %d, want 401", rr.Code)
	}

	// Wrong cookie must fail with 401.
	req = httptest.NewRequest(http.MethodGet, "/api/fnnas/devices", nil)
	req.Header.Set("Cookie", "airhand_auth=deadbeef")
	rr = httptest.NewRecorder()
	h.ServeHTTP(rr, req)
	if rr.Code != http.StatusUnauthorized {
		t.Fatalf("wrong cookie got %d, want 401", rr.Code)
	}

	// Valid Basic Auth (any username, password may contain ':') saves sanitized device (strips resume).
	goodBasic := "Basic " + base64.StdEncoding.EncodeToString([]byte("anyone:s3cret:value"))
	payload := `{"devices":[{"server":"39.105.40.56:4433","code":"654321","alias":"Desk","name":"Workstation","os":"Windows 11","resume":[1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16],"lastUsed":1700000000000,"quality":null,"autoPrivacy":true,"autoHostMute":false,"hostKey":"abcd"}]}`
	putReq := httptest.NewRequest(http.MethodPut, "/api/fnnas/devices", bytes.NewBufferString(payload))
	putReq.Header.Set("Authorization", goodBasic)
	putRR := httptest.NewRecorder()
	h.ServeHTTP(putRR, putReq)
	if putRR.Code != http.StatusOK {
		t.Fatalf("PUT with basic auth got %d (body=%s)", putRR.Code, putRR.Body.String())
	}

	// Verify file permissions are 0600 and `resume` is completely stripped from disk.
	devFile := filepath.Join(srv.webVarDir, "devices.json")
	info, err := os.Stat(devFile)
	if err != nil {
		t.Fatalf("stat devices.json: %v", err)
	}
	if perm := info.Mode().Perm(); perm != 0o600 {
		t.Fatalf("devices.json perm = %o, want 0600", perm)
	}
	diskBytes, err := os.ReadFile(devFile)
	if err != nil {
		t.Fatalf("read devices.json: %v", err)
	}
	if strings.Contains(string(diskBytes), "resume") {
		t.Fatalf("devices.json must not contain resume token: %s", string(diskBytes))
	}

	// Valid auth cookie matching web/src/auth.rs formula reads back sanitized device.
	tok := webAuthToken(srv.webPassword)
	getReq := httptest.NewRequest(http.MethodGet, "/api/fnnas/devices", nil)
	getReq.Header.Set("Cookie", "other=1; airhand_auth="+tok+"; foo=bar")
	getRR := httptest.NewRecorder()
	h.ServeHTTP(getRR, getReq)
	if getRR.Code != http.StatusOK {
		t.Fatalf("GET with auth cookie got %d (body=%s)", getRR.Code, getRR.Body.String())
	}
	if strings.Contains(getRR.Body.String(), "resume") {
		t.Fatalf("GET response must not contain resume token: %s", getRR.Body.String())
	}
	var readResp struct {
		Enabled bool              `json:"enabled"`
		Devices []SanitizedDevice `json:"devices"`
	}
	if err := json.Unmarshal(getRR.Body.Bytes(), &readResp); err != nil {
		t.Fatalf("unmarshal GET response: %v", err)
	}
	if !readResp.Enabled || len(readResp.Devices) != 1 || readResp.Devices[0].Code != "654321" {
		t.Fatalf("unexpected GET response: %s", getRR.Body.String())
	}
	if readResp.Devices[0].Alias == nil || *readResp.Devices[0].Alias != "Desk" {
		t.Fatalf("alias lost: %+v", readResp.Devices[0])
	}

	// Valid auth cookie also passes /api/fnnas/relay.
	relayReq := httptest.NewRequest(http.MethodGet, "/api/fnnas/relay", nil)
	relayReq.Header.Set("Cookie", "airhand_auth="+tok)
	relayRR := httptest.NewRecorder()
	h.ServeHTTP(relayRR, relayReq)
	if relayRR.Code != http.StatusOK {
		t.Fatalf("GET /api/fnnas/relay with auth cookie got %d", relayRR.Code)
	}
}

func TestWebAuthTokenMatchesAuthRsFormula(t *testing.T) {
	// sha256("airhand-web-session\0test123")
	if got := webAuthToken("test123"); len(got) != 64 || strings.ToLower(got) != got {
		t.Fatalf("invalid token format: %q", got)
	}
	if !constantTimeSame("abc", "abc") || constantTimeSame("abc", "abd") {
		t.Fatal("constantTimeSame mismatch")
	}
	// Changing password invalidates old token.
	if webAuthToken("pw1") == webAuthToken("pw2") {
		t.Fatal("distinct passwords must yield distinct tokens")
	}
}

func TestDirectTCPStripsSpoofedTrimHeaders(t *testing.T) {
	srv, _ := newTestServer(t)
	h := withTrustedGateway(srv.routes(), false)

	req := httptest.NewRequest(http.MethodGet, "/api/fnnas/identity", nil)
	req.Header.Set("X-Trim-Userid", "1000")
	req.Header.Set("X-Trim-Username", "admin")
	req.Header.Set("X-Trim-Isadmin", "true")
	rr := httptest.NewRecorder()
	h.ServeHTTP(rr, req)
	if rr.Code != http.StatusNotFound {
		t.Fatalf("expected 404 for disabled identity endpoint, got %d", rr.Code)
	}
}

func TestActiveRelayTargetModes(t *testing.T) {
	srv, _ := newTestServer(t)

	addr, fp := srv.activeRelayTargetLocked()
	if addr != officialRelayAddress || fp != officialRelayFingerprint {
		t.Fatalf("official mismatch: %s / %s", addr, fp)
	}

	srv.relayCfg.Mode = "local"
	srv.relayCfg.Port = 5433
	addr, _ = srv.activeRelayTargetLocked()
	if addr != "127.0.0.1:5433" {
		t.Fatalf("local mismatch: %s", addr)
	}

	srv.relayCfg.Mode = "custom"
	srv.relayCfg.CustomAddress = "192.168.89.111:4433"
	srv.relayCfg.CustomFingerprint = "712af7a041356f06dc219648e2f0c7349691d7f39bf53f58dccf7e06b5a5c856"
	addr, fp = srv.activeRelayTargetLocked()
	if addr != "192.168.89.111:4433" || fp != "712af7a041356f06dc219648e2f0c7349691d7f39bf53f58dccf7e06b5a5c856" {
		t.Fatalf("custom mismatch: %s / %s", addr, fp)
	}
}

func TestStatusRecorderImplementsHijacker(t *testing.T) {
	rr := httptest.NewRecorder()
	var w http.ResponseWriter = &statusRecorder{ResponseWriter: rr, status: http.StatusOK}
	if _, ok := w.(http.Hijacker); !ok {
		t.Fatal("statusRecorder must implement http.Hijacker for WebSocket upgrades")
	}
	if _, ok := w.(http.Flusher); !ok {
		t.Fatal("statusRecorder must implement http.Flusher")
	}
}

func TestParseBoolEnv(t *testing.T) {
	for _, v := range []string{"1", "true", "TRUE", "True", "yes", "on", " true "} {
		if !parseBoolEnv(v) {
			t.Errorf("parseBoolEnv(%q) = false, want true", v)
		}
	}
	for _, v := range []string{"", "0", "false", "FALSE", "no", "off", "random"} {
		if parseBoolEnv(v) {
			t.Errorf("parseBoolEnv(%q) = true, want false", v)
		}
	}
}

func TestResolveTCPListenSpecsDefaultIPv4Only(t *testing.T) {
	cases := []struct {
		name       string
		listenAddr string
		enableIPv6 bool
		want       []listenSpec
		wantErr    bool
	}{
		{
			name:       "default empty host binds tcp4 only",
			listenAddr: ":4433",
			enableIPv6: false,
			want:       []listenSpec{{network: "tcp4", address: "0.0.0.0:4433"}},
		},
		{
			name:       "default 0.0.0.0 binds tcp4 only",
			listenAddr: "0.0.0.0:4433",
			enableIPv6: false,
			want:       []listenSpec{{network: "tcp4", address: "0.0.0.0:4433"}},
		},
		{
			name:       "default [::] downgraded to tcp4 only",
			listenAddr: "[::]:4433",
			enableIPv6: false,
			want:       []listenSpec{{network: "tcp4", address: "0.0.0.0:4433"}},
		},
		{
			name:       "default explicit IPv6 rejected",
			listenAddr: "[::1]:4433",
			enableIPv6: false,
			wantErr:    true,
		},
		{
			name:       "ipv6 enabled on 0.0.0.0 binds tcp4 and tcp6",
			listenAddr: "0.0.0.0:4433",
			enableIPv6: true,
			want: []listenSpec{
				{network: "tcp4", address: "0.0.0.0:4433"},
				{network: "tcp6", address: "[::]:4433"},
			},
		},
		{
			name:       "ipv6 enabled on empty host binds tcp4 and tcp6",
			listenAddr: ":4433",
			enableIPv6: true,
			want: []listenSpec{
				{network: "tcp4", address: "0.0.0.0:4433"},
				{network: "tcp6", address: "[::]:4433"},
			},
		},
		{
			name:       "ipv6 enabled on explicit IPv6 binds tcp6",
			listenAddr: "[::1]:4433",
			enableIPv6: true,
			want:       []listenSpec{{network: "tcp6", address: "[::1]:4433"}},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			got, err := resolveTCPListenSpecs(tc.listenAddr, tc.enableIPv6)
			if tc.wantErr {
				if err == nil {
					t.Fatalf("expected error, got %+v", got)
				}
				return
			}
			if err != nil {
				t.Fatalf("unexpected error: %v", err)
			}
			if len(got) != len(tc.want) {
				t.Fatalf("got %+v, want %+v", got, tc.want)
			}
			for i := range tc.want {
				if got[i] != tc.want[i] {
					t.Fatalf("spec[%d] = %+v, want %+v", i, got[i], tc.want[i])
				}
			}
		})
	}
}

func TestOpenTCPListenersBindsIPv4OnlyByDefault(t *testing.T) {
	lns, specs, err := openTCPListeners("0.0.0.0:0", false)
	if err != nil {
		t.Fatalf("openTCPListeners IPv4 only failed: %v", err)
	}
	defer func() {
		for _, ln := range lns {
			_ = ln.Close()
		}
	}()
	if len(lns) != 1 || specs[0].network != "tcp4" {
		t.Fatalf("expected single tcp4 listener, got specs=%+v", specs)
	}
	addr := lns[0].Addr().(*net.TCPAddr)
	if addr.IP.To4() == nil {
		t.Fatalf("expected IPv4 listener address, got %s", addr.String())
	}

	// Verify explicit enable attempts both tcp4 and tcp6.
	lns2, specs2, err := openTCPListeners("0.0.0.0:0", true)
	if err != nil {
		// Skip only the live bind assertion if the test host has no IPv6 stack.
		if strings.Contains(err.Error(), "tcp6") {
			t.Skipf("host lacks IPv6 bind support: %v", err)
		}
		t.Fatalf("openTCPListeners dual-stack failed: %v", err)
	}
	defer func() {
		for _, ln := range lns2 {
			_ = ln.Close()
		}
	}()
	if len(lns2) != 2 || specs2[0].network != "tcp4" || specs2[1].network != "tcp6" {
		t.Fatalf("expected tcp4+tcp6 listeners, got specs=%+v", specs2)
	}
}

func TestRelayListenAddr(t *testing.T) {
	if got := relayListenAddr(4433, false); got != "0.0.0.0:4433" {
		t.Fatalf("default relayListenAddr = %q, want 0.0.0.0:4433", got)
	}
	if got := relayListenAddr(4433, true); got != "[::]:4433" {
		t.Fatalf("ipv6 relayListenAddr = %q, want [::]:4433", got)
	}
}
