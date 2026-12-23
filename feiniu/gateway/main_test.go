package main

import (
	"encoding/json"
	"io"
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
		{"prefixed identity", "/app/cloud.skyp.airhand/api/fnnas/identity", 200, `"userId":"1000"`, map[string]string{
			"X-Trim-Userid":   "1000",
			"X-Trim-Username": "alice",
			"X-Trim-Isadmin":  "true",
		}},
		{"stripped identity", "/api/fnnas/identity", 200, `"username":"bob"`, map[string]string{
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

func TestDevicesRequireTrustedHeader(t *testing.T) {
	srv, _ := newTestServer(t)
	h := srv.routes()

	req := httptest.NewRequest(http.MethodGet, "/app/cloud.skyp.airhand/api/fnnas/devices", nil)
	rr := httptest.NewRecorder()
	h.ServeHTTP(rr, req)
	if rr.Code != http.StatusUnauthorized {
		t.Fatalf("expected 401 without X-Trim-Userid, got %d", rr.Code)
	}

	req2 := httptest.NewRequest(http.MethodGet, "/app/cloud.skyp.airhand/api/fnnas/devices", nil)
	req2.Header.Set("X-Trim-Userid", "1000")
	rr2 := httptest.NewRecorder()
	h.ServeHTTP(rr2, req2)
	if rr2.Code != http.StatusOK {
		t.Fatalf("expected 200 with X-Trim-Userid, got %d", rr2.Code)
	}
	var payload map[string]any
	if err := json.Unmarshal(rr2.Body.Bytes(), &payload); err != nil {
		t.Fatalf("invalid json: %v", err)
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
	if rr.Code != http.StatusOK {
		t.Fatalf("expected 200, got %d", rr.Code)
	}
	var id Identity
	if err := json.Unmarshal(rr.Body.Bytes(), &id); err != nil {
		t.Fatalf("invalid json: %v", err)
	}
	if id.Authenticated || id.UserID != "" || id.IsAdmin {
		t.Fatalf("expected spoofed headers to be stripped over TCP, got %+v", id)
	}

	req2 := httptest.NewRequest(http.MethodGet, "/api/fnnas/devices", nil)
	req2.Header.Set("X-Trim-Userid", "1000")
	rr2 := httptest.NewRecorder()
	h.ServeHTTP(rr2, req2)
	if rr2.Code != http.StatusUnauthorized {
		t.Fatalf("expected 401 over untrusted TCP even with spoofed X-Trim-Userid, got %d", rr2.Code)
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
