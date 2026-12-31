// Lightweight fnOS unified-gateway sidecar for Airhand.
// Listens on app.sock (and optional TCP listen addr for local verification),
// handles /app/airhand prefix stripping, trusts only gateway-injected
// X-Trim-Userid / X-Trim-Isadmin / X-Trim-Username headers, persists per-user
// recent devices privately, manages the 3 relay modes + airhand-server,
// reads cert.pem SHA-256 fingerprint, enumerates host IPs, and proxies
// HTTP/WebSocket traffic to upstream airhand-web.
package main

import (
	"bufio"
	"context"
	"crypto/sha256"
	"crypto/subtle"
	"crypto/x509"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"encoding/pem"
	"errors"
	"flag"
	"fmt"
	"io"
	"log"
	"net"
	"net/http"
	"net/http/httputil"
	"net/url"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"time"
)

const (
	officialRelayHost        = "39.105.40.56"
	officialRelayPort        = 4433
	officialRelayAddress     = "39.105.40.56:4433"
	officialRelayFingerprint = "5c1e5ad85089bfa938b8b7f5008076c42ad6dfe3aee5e623300ef93d0efa8fbe"
	authCookieName           = "airhand_auth"
	maxSavedDevices          = 50
)

// SanitizedDevice stores only non-credential device metadata and preferences.
// The `resume` token is intentionally omitted so saved records can never bypass
// host confirmation/PIN. `hostKey` is kept optional for TOFU verification.
type SanitizedDevice struct {
	Server          string          `json:"server"`
	Code            string          `json:"code"`
	Alias           *string         `json:"alias"`
	Name            string          `json:"name"`
	OS              string          `json:"os"`
	LastUsed        int64           `json:"lastUsed"`
	Quality         json.RawMessage `json:"quality"`
	Mouse           json.RawMessage `json:"mouse,omitempty"`
	SwapCtrlCommand *bool           `json:"swapCtrlCommand,omitempty"`
	AutoPrivacy     *bool           `json:"autoPrivacy,omitempty"`
	AutoHostMute    *bool           `json:"autoHostMute,omitempty"`
	ViewStyle       json.RawMessage `json:"viewStyle,omitempty"`
	VirtualDisplay  json.RawMessage `json:"virtualDisplay,omitempty"`
	HostKey         *string         `json:"hostKey,omitempty"`
}

type Identity struct {
	Authenticated bool   `json:"authenticated"`
	UserID        string `json:"userId"`
	Username      string `json:"username"`
	IsAdmin       bool   `json:"isAdmin"`
}

type RelayConfig struct {
	Mode              string `json:"mode"`
	Port              int    `json:"port"`
	ExternalHost      string `json:"externalHost"`
	CustomAddress     string `json:"customAddress"`
	CustomFingerprint string `json:"customFingerprint"`
	MaxSessions       int    `json:"maxSessions"`
	MaxFileSize       string `json:"maxFileSize"`
}

type HostAddress struct {
	IP            string `json:"ip"`
	InterfaceName string `json:"interfaceName"`
	Family        string `json:"family"`
	Address       string `json:"address"`
}

type RelayStatus struct {
	Available           bool          `json:"available"`
	Config              RelayConfig   `json:"config"`
	Running             bool          `json:"running"`
	ActiveAddress       string        `json:"activeAddress"`
	ActiveFingerprint   string        `json:"activeFingerprint"`
	OfficialAddress     string        `json:"officialAddress"`
	OfficialFingerprint string        `json:"officialFingerprint"`
	LocalFingerprint    *string       `json:"localFingerprint"`
	HostAddresses       []HostAddress `json:"hostAddresses"`
	Error               *string       `json:"error"`
}

type Server struct {
	prefix       string
	dataDir      string
	relayBin     string
	relayDataDir string
	webBin       string
	webListen    string
	webRoot      string
	webVarDir    string
	webName      string
	webPassword  string
	webLogLevel  string
	enableIPv6   bool
	wwwDir       string
	proxy        *httputil.ReverseProxy
	allowAnonDev bool

	mu         sync.Mutex
	relayCfg   RelayConfig
	relayCmd   *exec.Cmd
	relayError string
	webCmd     *exec.Cmd
}

func parseBoolEnv(v string) bool {
	switch strings.ToLower(strings.TrimSpace(v)) {
	case "1", "true", "yes", "on":
		return true
	default:
		return false
	}
}

type listenSpec struct {
	network string
	address string
}

// resolveTCPListenSpecs determines which TCP listeners to bind.
// By default (enableIPv6 == false), the gateway binds IPv4 only ("tcp4") so
// dual-stack or public IPv6 4433/TCP is never exposed unintentionally.
// Only when enableIPv6 is explicitly true does a wildcard bind add a "tcp6" listener.
func resolveTCPListenSpecs(listenAddr string, enableIPv6 bool) ([]listenSpec, error) {
	host, port, err := net.SplitHostPort(strings.TrimSpace(listenAddr))
	if err != nil {
		return nil, fmt.Errorf("invalid listen address %q: %w", listenAddr, err)
	}
	isWildcard := host == "" || host == "0.0.0.0" || host == "::"
	if isWildcard {
		specs := []listenSpec{
			{network: "tcp4", address: net.JoinHostPort("0.0.0.0", port)},
		}
		if enableIPv6 {
			specs = append(specs, listenSpec{network: "tcp6", address: net.JoinHostPort("::", port)})
		}
		return specs, nil
	}
	if ip := net.ParseIP(host); ip != nil && ip.To4() == nil {
		if !enableIPv6 {
			return nil, fmt.Errorf("IPv6 listen address %q rejected because AIRHAND_ENABLE_IPV6 is not enabled", listenAddr)
		}
		return []listenSpec{{network: "tcp6", address: net.JoinHostPort(host, port)}}, nil
	}
	return []listenSpec{{network: "tcp4", address: net.JoinHostPort(host, port)}}, nil
}

func openTCPListeners(listenAddr string, enableIPv6 bool) ([]net.Listener, []listenSpec, error) {
	specs, err := resolveTCPListenSpecs(listenAddr, enableIPv6)
	if err != nil {
		return nil, nil, err
	}
	var opened []net.Listener
	for _, spec := range specs {
		ln, err := net.Listen(spec.network, spec.address)
		if err != nil {
			for _, prev := range opened {
				_ = prev.Close()
			}
			return nil, nil, fmt.Errorf("listen %s %s: %w", spec.network, spec.address, err)
		}
		opened = append(opened, ln)
	}
	return opened, specs, nil
}

func relayListenAddr(port int, enableIPv6 bool) string {
	if enableIPv6 {
		return "[::]:" + strconv.Itoa(port)
	}
	return "0.0.0.0:" + strconv.Itoa(port)
}

func defaultRelayConfig() RelayConfig {
	return RelayConfig{
		Mode:        "official",
		Port:        officialRelayPort,
		MaxSessions: 4,
		MaxFileSize: "50MiB",
	}
}

func main() {
	var (
		socketPath   = flag.String("socket", "", "Unix domain socket path (e.g. app.sock)")
		listenAddr   = flag.String("listen", "", "Optional TCP listen address (e.g. 127.0.0.1:4488)")
		upstreamURL  = flag.String("upstream", "http://127.0.0.1:4433", "Upstream airhand-web URL")
		wwwDir       = flag.String("www", "", "Optional static www directory fallback (for standalone dev)")
		dataDir      = flag.String("data-dir", "./data", "Private app data directory")
		relayBin     = flag.String("relay-bin", "", "Path to airhand-server binary")
		relayDataDir = flag.String("relay-data-dir", "", "Directory containing airhand-server cert.pem")
		webBin       = flag.String("web-bin", "", "Path to airhand-web binary (managed & restarted on relay switch)")
		webListen    = flag.String("web-listen", "", "Internal listen addr for managed airhand-web (e.g. 127.0.0.1:14433)")
		webVarDir    = flag.String("web-var-dir", "", "Directory for airhand-web cert/key/identity/trust")
		webName      = flag.String("web-name", "Airhand (fnOS)", "AIRHAND_NAME for managed airhand-web")
		webLogLevel  = flag.String("web-log-level", "info", "RUST_LOG level for managed airhand-web")
		enableIPv6   = flag.Bool("enable-ipv6", parseBoolEnv(os.Getenv("AIRHAND_ENABLE_IPV6")), "Also bind IPv6 listener ([::]:<port>); default false (IPv4 only)")
		prefix       = flag.String("prefix", "/app/cloud.skyp.airhand", "fnOS gateway URL prefix to strip")
		allowAnonDev = flag.Bool("allow-anon-dev", false, "Allow anonymous local testing without X-Trim-Userid")
	)
	flag.Parse()

	if *socketPath == "" && *listenAddr == "" {
		log.Fatal("at least one of --socket or --listen is required")
	}
	if err := os.MkdirAll(filepath.Join(*dataDir, "devices"), 0o700); err != nil {
		log.Fatalf("create data dir: %v", err)
	}
	if *relayDataDir == "" {
		*relayDataDir = filepath.Join(*dataDir, "relay")
	}

	var proxy *httputil.ReverseProxy
	if *upstreamURL != "" {
		u, err := url.Parse(*upstreamURL)
		if err != nil {
			log.Fatalf("parse upstream url: %v", err)
		}
		proxy = httputil.NewSingleHostReverseProxy(u)
		proxy.ErrorHandler = func(w http.ResponseWriter, r *http.Request, err error) {
			http.Error(w, "upstream unavailable: "+err.Error(), http.StatusBadGateway)
		}
	}

	srv := &Server{
		prefix:       strings.TrimSuffix(*prefix, "/"),
		dataDir:      *dataDir,
		relayBin:     *relayBin,
		relayDataDir: *relayDataDir,
		webBin:       *webBin,
		webListen:    *webListen,
		webRoot:      *wwwDir,
		webVarDir:    *webVarDir,
		webName:      *webName,
		webPassword:  os.Getenv("AIRHAND_WEB_PASSWORD"),
		webLogLevel:  *webLogLevel,
		enableIPv6:   *enableIPv6,
		wwwDir:       *wwwDir,
		proxy:        proxy,
		allowAnonDev: *allowAnonDev,
		relayCfg:     defaultRelayConfig(),
	}
	srv.loadRelayConfig()
	if srv.relayCfg.Mode == "local" && srv.relayBin != "" {
		if err := srv.startLocalRelayLocked(); err != nil {
			srv.relayError = err.Error()
			log.Printf("warning: failed to start local relay: %v", err)
		}
	}
	if srv.webBin != "" && srv.webListen != "" {
		if err := srv.restartWebLocked(); err != nil {
			srv.relayError = err.Error()
			log.Printf("warning: failed to start managed airhand-web: %v", err)
		}
	}

	handler := srv.routes()
	errCh := make(chan error, 4)
	var listeners []net.Listener

	if *socketPath != "" {
		_ = os.Remove(*socketPath)
		if err := os.MkdirAll(filepath.Dir(*socketPath), 0o755); err != nil {
			log.Fatalf("create socket parent dir: %v", err)
		}
		ln, err := net.Listen("unix", *socketPath)
		if err != nil {
			log.Fatalf("listen unix %s: %v", *socketPath, err)
		}
		if err := os.Chmod(*socketPath, 0o666); err != nil {
			log.Printf("warning: chmod 0666 %s: %v", *socketPath, err)
		}
		listeners = append(listeners, ln)
		log.Printf("listening on unix:%s (mode=0666, trustedGateway=true)", *socketPath)
		go func() { errCh <- http.Serve(ln, withTrustedGateway(handler, true)) }()
	}

	if *listenAddr != "" {
		rawListeners, specs, err := openTCPListeners(*listenAddr, *enableIPv6)
		if err != nil {
			log.Fatalf("%v", err)
		}
		certPath, keyPath := resolveTLSPairPaths(*webVarDir)
		for i, rawLn := range rawListeners {
			spec := specs[i]
			var tcpLn net.Listener = rawLn
			if certPath != "" && keyPath != "" {
				tcpLn = newDualProtoListener(rawLn, certPath, keyPath)
				log.Printf("listening on http+https://%s (network=%s, ipv6=%v, trustedGateway=false, cert=%s)", spec.address, spec.network, *enableIPv6, certPath)
			} else {
				log.Printf("listening on http://%s (network=%s, ipv6=%v, trustedGateway=false)", spec.address, spec.network, *enableIPv6)
			}
			listeners = append(listeners, tcpLn)
			lnCopy := tcpLn
			go func() { errCh <- http.Serve(lnCopy, withTrustedGateway(handler, false)) }()
		}
	}

	sigCh := make(chan os.Signal, 1)
	signal.Notify(sigCh, syscall.SIGINT, syscall.SIGTERM)

	select {
	case sig := <-sigCh:
		log.Printf("received signal %s, shutting down", sig)
	case err := <-errCh:
		if err != nil && !errors.Is(err, http.ErrServerClosed) {
			log.Printf("server error: %v", err)
		}
	}

	srv.mu.Lock()
	srv.stopWebLocked()
	srv.stopLocalRelayLocked()
	srv.mu.Unlock()
	for _, ln := range listeners {
		_ = ln.Close()
	}
	if *socketPath != "" {
		_ = os.Remove(*socketPath)
	}
}

type statusRecorder struct {
	http.ResponseWriter
	status int
}

func (sr *statusRecorder) WriteHeader(code int) {
	sr.status = code
	sr.ResponseWriter.WriteHeader(code)
}

func (sr *statusRecorder) Flush() {
	if f, ok := sr.ResponseWriter.(http.Flusher); ok {
		f.Flush()
	}
}

func (sr *statusRecorder) Hijack() (net.Conn, *bufio.ReadWriter, error) {
	h, ok := sr.ResponseWriter.(http.Hijacker)
	if !ok {
		return nil, nil, errors.New("underlying ResponseWriter does not implement http.Hijacker")
	}
	return h.Hijack()
}

func (sr *statusRecorder) Unwrap() http.ResponseWriter {
	return sr.ResponseWriter
}

func stripPrefix(rawPath, prefix string) string {
	p := prefix
	if p == "" {
		return rawPath
	}
	p = strings.TrimSuffix(p, "/")
	if rawPath == p {
		return "/"
	}
	if strings.HasPrefix(rawPath, p+"/") {
		stripped := strings.TrimPrefix(rawPath, p)
		if stripped == "" {
			return "/"
		}
		return stripped
	}
	return rawPath
}

func (s *Server) safeStaticPath(reqPath string) (string, bool) {
	if s.wwwDir == "" {
		return "", false
	}
	if strings.Contains(reqPath, "\x00") || strings.Contains(reqPath, "..") {
		return "", false
	}
	clean := filepath.Clean("/" + reqPath)
	rel := strings.TrimPrefix(clean, "/")
	base, err := filepath.Abs(s.wwwDir)
	if err != nil {
		return "", false
	}
	target := filepath.Join(base, filepath.FromSlash(rel))
	targetAbs, err := filepath.Abs(target)
	if err != nil {
		return "", false
	}
	if targetAbs != base && !strings.HasPrefix(targetAbs, base+string(filepath.Separator)) {
		return "", false
	}
	return targetAbs, true
}

func (s *Server) routes() http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		origPath := r.URL.Path
		if strings.Contains(origPath, "..") || strings.Contains(r.URL.RawPath, "..") {
			http.Error(w, "invalid path", http.StatusBadRequest)
			return
		}

		if r.TLS != nil {
			r.Header.Set("X-Forwarded-Proto", "https")
		} else {
			r.Header.Set("X-Forwarded-Proto", "http")
		}
		path := stripPrefix(origPath, s.prefix)
		if !strings.HasPrefix(path, "/") {
			path = "/" + path
		}

		r2 := r
		if path != origPath {
			cloned := r.Clone(r.Context())
			cloned.URL.Path = path
			cloned.URL.RawPath = ""
			r2 = cloned
		}

		// WebSocket upgrade requests must pass directly through the reverse proxy
		// without ResponseWriter wrapping so Hijack succeeds reliably.
		if strings.EqualFold(r.Header.Get("Upgrade"), "websocket") || path == "/ws" || strings.HasPrefix(path, "/ws/") {
			if s.proxy != nil {
				log.Printf("%s %s -> %s (ws-proxy)", r.Method, origPath, path)
				s.proxy.ServeHTTP(w, r2)
				return
			}
			http.NotFound(w, r2)
			return
		}

		rec := &statusRecorder{ResponseWriter: w, status: http.StatusOK}
		defer func() {
			log.Printf("%s %s -> %s (%d)", r.Method, origPath, path, rec.status)
		}()

		switch path {
		case "/healthz":
			rec.Header().Set("Content-Type", "text/plain; charset=utf-8")
			rec.WriteHeader(http.StatusOK)
			_, _ = rec.Write([]byte("ok"))
			return
		case "/api/fnnas/relay":
			if !s.requireWebAuth(rec, r2) {
				return
			}
			s.handleRelay(rec, r2)
			return
		case "/api/fnnas/devices":
			s.handleDevices(rec, r2)
			return
		case "/api/fnnas/identity":
			http.NotFound(rec, r2)
			return
		}

		// WebSocket and non-fnnas API requests always go to upstream airhand-web.
		if path == "/ws" || strings.HasPrefix(path, "/ws/") || strings.HasPrefix(path, "/api/") {
			if s.proxy != nil {
				s.proxy.ServeHTTP(rec, r2)
				return
			}
			http.NotFound(rec, r2)
			return
		}

		// Serve built frontend static assets (handles /, /index.html, /assets/*, /downloads/*, SPA fallback).
		if s.wwwDir != "" {
			if target, ok := s.safeStaticPath(path); ok {
				if st, err := os.Stat(target); err == nil && !st.IsDir() {
					http.ServeFile(rec, r2, target)
					return
				}
			}
			if path == "/" || path == "/index.html" || !strings.Contains(filepath.Base(path), ".") {
				indexPath := filepath.Join(s.wwwDir, "index.html")
				if _, err := os.Stat(indexPath); err == nil {
					http.ServeFile(rec, r2, indexPath)
					return
				}
			}
		}

		if s.proxy != nil {
			s.proxy.ServeHTTP(rec, r2)
			return
		}
		http.NotFound(rec, r2)
	})
}

type ctxKey string

const trustedGatewayKey ctxKey = "trustedGateway"

func withTrustedGateway(h http.Handler, trusted bool) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if !trusted {
			// Direct TCP traffic is NOT behind the fnOS unified gateway;
			// strip client-supplied identity headers to prevent spoofing.
			r = r.Clone(context.WithValue(r.Context(), trustedGatewayKey, false))
			r.Header.Del("X-Trim-Userid")
			r.Header.Del("X-Trim-Username")
			r.Header.Del("X-Trim-Isadmin")
		} else {
			r = r.Clone(context.WithValue(r.Context(), trustedGatewayKey, true))
		}
		h.ServeHTTP(w, r)
	})
}

func isTrustedGateway(r *http.Request) bool {
	v, ok := r.Context().Value(trustedGatewayKey).(bool)
	if !ok {
		return true
	}
	return v
}

func extractIdentity(r *http.Request) Identity {
	if !isTrustedGateway(r) {
		return Identity{Authenticated: false}
	}
	userID := strings.TrimSpace(r.Header.Get("X-Trim-Userid"))
	username := strings.TrimSpace(r.Header.Get("X-Trim-Username"))
	isAdminRaw := strings.TrimSpace(strings.ToLower(r.Header.Get("X-Trim-Isadmin")))
	isAdmin := isAdminRaw == "1" || isAdminRaw == "true" || isAdminRaw == "yes"
	return Identity{
		Authenticated: userID != "",
		UserID:        userID,
		Username:      username,
		IsAdmin:       isAdmin,
	}
}

func webAuthToken(password string) string {
	h := sha256.New()
	h.Write([]byte("airhand-web-session\x00"))
	h.Write([]byte(password))
	return hex.EncodeToString(h.Sum(nil))
}

func constantTimeSame(a, b string) bool {
	ha := sha256.Sum256([]byte(a))
	hb := sha256.Sum256([]byte(b))
	return subtle.ConstantTimeCompare(ha[:], hb[:]) == 1
}

func (s *Server) isRequestAuthenticated(r *http.Request) bool {
	if s.webPassword == "" {
		return true
	}
	wantToken := webAuthToken(s.webPassword)
	for _, rawCookie := range r.Header.Values("Cookie") {
		for _, part := range strings.Split(rawCookie, ";") {
			kv := strings.TrimSpace(part)
			if val, ok := strings.CutPrefix(kv, authCookieName+"="); ok {
				if constantTimeSame(val, wantToken) {
					return true
				}
			}
		}
	}
	if auth := r.Header.Get("Authorization"); auth != "" {
		if scheme, encoded, ok := strings.Cut(strings.TrimSpace(auth), " "); ok && strings.EqualFold(scheme, "basic") {
			if decoded, err := base64.StdEncoding.DecodeString(strings.TrimSpace(encoded)); err == nil {
				_, pass, hasColon := strings.Cut(string(decoded), ":")
				if !hasColon {
					pass = ""
				}
				if constantTimeSame(pass, s.webPassword) {
					return true
				}
			}
		}
	}
	return false
}

func (s *Server) requireWebAuth(w http.ResponseWriter, r *http.Request) bool {
	if s.isRequestAuthenticated(r) {
		return true
	}
	w.Header().Set("WWW-Authenticate", `Basic realm="Airhand", charset="UTF-8"`)
	writeJSON(w, http.StatusUnauthorized, map[string]any{"error": "unauthorized"})
	return false
}

func (s *Server) devicesFilePath() string {
	if s.webVarDir != "" {
		return filepath.Join(s.webVarDir, "devices.json")
	}
	return filepath.Join(s.dataDir, "devices.json")
}

func sanitizeDevices(raw []SanitizedDevice) []SanitizedDevice {
	out := make([]SanitizedDevice, 0, len(raw))
	for _, d := range raw {
		d.Server = strings.TrimSpace(d.Server)
		d.Code = strings.TrimSpace(d.Code)
		if d.Server == "" || d.Code == "" {
			continue
		}
		out = append(out, d)
		if len(out) >= maxSavedDevices {
			break
		}
	}
	return out
}

func writeFileAtomic0600(path string, data []byte) error {
	dir := filepath.Dir(path)
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return err
	}
	tmp, err := os.CreateTemp(dir, filepath.Base(path)+".tmp.*")
	if err != nil {
		return err
	}
	tmpPath := tmp.Name()
	cleanup := func() { _ = os.Remove(tmpPath) }
	if _, err := tmp.Write(data); err != nil {
		_ = tmp.Close()
		cleanup()
		return err
	}
	if err := tmp.Close(); err != nil {
		cleanup()
		return err
	}
	if err := os.Chmod(tmpPath, 0o600); err != nil {
		cleanup()
		return err
	}
	if err := os.Rename(tmpPath, path); err != nil {
		cleanup()
		return err
	}
	return nil
}

func writeJSON(w http.ResponseWriter, code int, v any) {
	w.Header().Set("Content-Type", "application/json; charset=utf-8")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(code)
	_ = json.NewEncoder(w).Encode(v)
}

func (s *Server) handleIdentity(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodGet {
		http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
		return
	}
	writeJSON(w, http.StatusOK, extractIdentity(r))
}

func (s *Server) handleDevices(w http.ResponseWriter, r *http.Request) {
	if s.webPassword == "" {
		switch r.Method {
		case http.MethodGet:
			writeJSON(w, http.StatusOK, map[string]any{"enabled": false, "devices": nil})
		case http.MethodPut:
			writeJSON(w, http.StatusForbidden, map[string]any{"enabled": false, "error": "device persistence requires AIRHAND_WEB_PASSWORD"})
		default:
			http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
		}
		return
	}
	if !s.requireWebAuth(w, r) {
		return
	}
	file := s.devicesFilePath()

	switch r.Method {
	case http.MethodGet:
		raw, err := os.ReadFile(file)
		if err != nil {
			writeJSON(w, http.StatusOK, map[string]any{"enabled": true, "devices": []SanitizedDevice{}})
			return
		}
		var devices []SanitizedDevice
		if err := json.Unmarshal(raw, &devices); err != nil {
			devices = []SanitizedDevice{}
		}
		writeJSON(w, http.StatusOK, map[string]any{"enabled": true, "devices": sanitizeDevices(devices)})
	case http.MethodPut:
		var payload struct {
			Devices []SanitizedDevice `json:"devices"`
		}
		if err := json.NewDecoder(io.LimitReader(r.Body, 2<<20)).Decode(&payload); err != nil {
			writeJSON(w, http.StatusBadRequest, map[string]any{"error": "invalid json payload"})
			return
		}
		clean := sanitizeDevices(payload.Devices)
		data, err := json.MarshalIndent(clean, "", "  ")
		if err != nil {
			writeJSON(w, http.StatusInternalServerError, map[string]any{"error": err.Error()})
			return
		}
		if err := writeFileAtomic0600(file, data); err != nil {
			writeJSON(w, http.StatusInternalServerError, map[string]any{"error": err.Error()})
			return
		}
		writeJSON(w, http.StatusOK, map[string]any{"ok": true, "enabled": true, "count": len(clean)})
	default:
		http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
	}
}

func (s *Server) relayConfigPath() string {
	return filepath.Join(s.dataDir, "relay.json")
}

func (s *Server) loadRelayConfig() {
	raw, err := os.ReadFile(s.relayConfigPath())
	if err != nil {
		return
	}
	var cfg RelayConfig
	if err := json.Unmarshal(raw, &cfg); err != nil {
		return
	}
	if cfg.Mode != "official" && cfg.Mode != "local" && cfg.Mode != "custom" {
		cfg.Mode = "official"
	}
	if cfg.Port < 1 || cfg.Port > 65535 {
		cfg.Port = officialRelayPort
	}
	if cfg.MaxSessions <= 0 {
		cfg.MaxSessions = 4
	}
	if cfg.MaxFileSize == "" {
		cfg.MaxFileSize = "50MiB"
	}
	s.relayCfg = cfg
}

func (s *Server) saveRelayConfigLocked() error {
	data, err := json.MarshalIndent(s.relayCfg, "", "  ")
	if err != nil {
		return err
	}
	tmp := s.relayConfigPath() + ".tmp"
	if err := os.WriteFile(tmp, data, 0o600); err != nil {
		return err
	}
	return os.Rename(tmp, s.relayConfigPath())
}

func (s *Server) readLocalFingerprint() *string {
	candidates := []string{
		filepath.Join(s.relayDataDir, "cert.pem"),
		filepath.Join(s.dataDir, "cert.pem"),
	}
	for _, p := range candidates {
		raw, err := os.ReadFile(p)
		if err != nil {
			continue
		}
		block, _ := pem.Decode(raw)
		if block == nil || block.Type != "CERTIFICATE" {
			continue
		}
		if _, err := x509.ParseCertificate(block.Bytes); err != nil {
			continue
		}
		sum := sha256.Sum256(block.Bytes)
		fp := hex.EncodeToString(sum[:])
		return &fp
	}
	return nil
}

func enumerateHostAddresses(port int) []HostAddress {
	if port < 1 || port > 65535 {
		port = officialRelayPort
	}
	ifaces, err := net.Interfaces()
	if err != nil {
		return []HostAddress{}
	}
	out := make([]HostAddress, 0)
	seen := make(map[string]bool)
	for _, iface := range ifaces {
		if iface.Flags&net.FlagUp == 0 || iface.Flags&net.FlagLoopback != 0 {
			continue
		}
		addrs, err := iface.Addrs()
		if err != nil {
			continue
		}
		for _, addr := range addrs {
			var ip net.IP
			switch v := addr.(type) {
			case *net.IPNet:
				ip = v.IP
			case *net.IPAddr:
				ip = v.IP
			}
			if ip == nil || ip.IsLoopback() || ip.IsLinkLocalUnicast() || ip.IsLinkLocalMulticast() || ip.IsMulticast() || ip.IsUnspecified() {
				continue
			}
			ipStr := ip.String()
			if seen[ipStr] {
				continue
			}
			seen[ipStr] = true
			family := "ipv6"
			combined := fmt.Sprintf("[%s]:%d", ipStr, port)
			if ip.To4() != nil {
				family = "ipv4"
				combined = fmt.Sprintf("%s:%d", ipStr, port)
			}
			out = append(out, HostAddress{
				IP:            ipStr,
				InterfaceName: iface.Name,
				Family:        family,
				Address:       combined,
			})
		}
	}
	sort.Slice(out, func(i, j int) bool {
		if out[i].Family != out[j].Family {
			return out[i].Family == "ipv4"
		}
		if out[i].InterfaceName != out[j].InterfaceName {
			return out[i].InterfaceName < out[j].InterfaceName
		}
		return out[i].IP < out[j].IP
	})
	return out
}

func (s *Server) buildRelayStatusLocked() RelayStatus {
	fp := s.readLocalFingerprint()
	running := false
	if s.relayCmd != nil && s.relayCmd.Process != nil {
		if s.relayCmd.ProcessState == nil {
			running = true
		}
	}
	activeAddr := officialRelayAddress
	activeFp := officialRelayFingerprint
	switch s.relayCfg.Mode {
	case "local":
		if strings.TrimSpace(s.relayCfg.ExternalHost) != "" {
			activeAddr = fmt.Sprintf("%s:%d", strings.TrimSpace(s.relayCfg.ExternalHost), s.relayCfg.Port)
		} else {
			activeAddr = fmt.Sprintf("127.0.0.1:%d", s.relayCfg.Port)
		}
		if fp != nil {
			activeFp = *fp
		} else {
			activeFp = ""
		}
	case "custom":
		activeAddr = strings.TrimSpace(s.relayCfg.CustomAddress)
		activeFp = strings.TrimSpace(s.relayCfg.CustomFingerprint)
	}
	var errPtr *string
	if s.relayError != "" {
		msg := s.relayError
		errPtr = &msg
	}
	return RelayStatus{
		Available:           true,
		Config:              s.relayCfg,
		Running:             running,
		ActiveAddress:       activeAddr,
		ActiveFingerprint:   activeFp,
		OfficialAddress:     officialRelayAddress,
		OfficialFingerprint: officialRelayFingerprint,
		LocalFingerprint:    fp,
		HostAddresses:       enumerateHostAddresses(s.relayCfg.Port),
		Error:               errPtr,
	}
}

func (s *Server) startLocalRelayLocked() error {
	s.stopLocalRelayLocked()
	if s.relayBin == "" {
		return errors.New("airhand-server binary path not configured")
	}
	if _, err := os.Stat(s.relayBin); err != nil {
		return fmt.Errorf("airhand-server not found: %w", err)
	}
	if err := os.MkdirAll(s.relayDataDir, 0o700); err != nil {
		return err
	}
	listen := relayListenAddr(s.relayCfg.Port, s.enableIPv6)
	cmd := exec.Command(s.relayBin)
	cmd.Env = append(os.Environ(),
		"NO_COLOR=1",
		"AIRHAND_LISTEN="+listen,
		"AIRHAND_CERT="+filepath.Join(s.relayDataDir, "cert.pem"),
		"AIRHAND_KEY="+filepath.Join(s.relayDataDir, "key.pem"),
		"AIRHAND_DB="+filepath.Join(s.relayDataDir, "airhand.db"),
	)
	cmd.Stdout = os.Stdout
	cmd.Stderr = os.Stderr
	if err := cmd.Start(); err != nil {
		return err
	}
	s.relayCmd = cmd
	s.relayError = ""
	go func(c *exec.Cmd) {
		_ = c.Wait()
	}(cmd)
	certPath := filepath.Join(s.relayDataDir, "cert.pem")
	for i := 0; i < 20; i++ {
		if _, err := os.Stat(certPath); err == nil {
			break
		}
		time.Sleep(100 * time.Millisecond)
	}
	return nil
}

func (s *Server) activeRelayTargetLocked() (string, string) {
	switch s.relayCfg.Mode {
	case "local":
		fp := ""
		if p := s.readLocalFingerprint(); p != nil {
			fp = *p
		}
		return fmt.Sprintf("127.0.0.1:%d", s.relayCfg.Port), fp
	case "custom":
		return strings.TrimSpace(s.relayCfg.CustomAddress), strings.TrimSpace(s.relayCfg.CustomFingerprint)
	default:
		return officialRelayAddress, officialRelayFingerprint
	}
}

func (s *Server) stopWebLocked() {
	if s.webCmd == nil || s.webCmd.Process == nil {
		s.webCmd = nil
		return
	}
	_ = s.webCmd.Process.Signal(syscall.SIGTERM)
	done := make(chan struct{})
	go func(c *exec.Cmd) {
		_, _ = c.Process.Wait()
		close(done)
	}(s.webCmd)
	select {
	case <-done:
	case <-time.After(2 * time.Second):
		_ = s.webCmd.Process.Kill()
	}
	s.webCmd = nil
}

func (s *Server) restartWebLocked() error {
	if s.webBin == "" || s.webListen == "" {
		return nil
	}
	if _, err := os.Stat(s.webBin); err != nil {
		return fmt.Errorf("airhand-web not found: %w", err)
	}
	s.stopWebLocked()
	if s.webVarDir != "" {
		_ = os.MkdirAll(s.webVarDir, 0o700)
	}
	targetAddr, targetFp := s.activeRelayTargetLocked()
	logLevel := s.webLogLevel
	if logLevel == "" {
		logLevel = "info"
	}
	cmd := exec.Command(s.webBin)
	env := append(os.Environ(),
		"NO_COLOR=1",
		"AIRHAND_NAME="+s.webName,
		"AIRHAND_WEB_LISTEN="+s.webListen,
		"AIRHAND_WEB_ROOT="+s.webRoot,
		"AIRHAND_WEB_PASSWORD="+s.webPassword,
		"AIRHAND_SERVER="+targetAddr,
		"AIRHAND_SERVER_FP="+targetFp,
		"RUST_LOG="+logLevel+",quinn=warn,quinn_proto=warn",
	)
	if s.webVarDir != "" {
		env = append(env,
			"AIRHAND_WEB_CERT="+filepath.Join(s.webVarDir, "cert.pem"),
			"AIRHAND_WEB_KEY="+filepath.Join(s.webVarDir, "key.pem"),
			"AIRHAND_WEB_IDENTITY="+filepath.Join(s.webVarDir, "controller-key.txt"),
			"AIRHAND_SERVER_TRUST="+filepath.Join(s.webVarDir, "server-trust.txt"),
		)
	}
	cmd.Env = env
	cmd.Stdout = os.Stdout
	cmd.Stderr = os.Stderr
	log.Printf("starting managed airhand-web on %s (mode=%s, relay=%s, pinned=%v)", s.webListen, s.relayCfg.Mode, targetAddr, targetFp != "")
	if err := cmd.Start(); err != nil {
		return err
	}
	s.webCmd = cmd
	go func(c *exec.Cmd) {
		_ = c.Wait()
	}(cmd)
	for i := 0; i < 30; i++ {
		conn, err := net.DialTimeout("tcp", s.webListen, 100*time.Millisecond)
		if err == nil {
			_ = conn.Close()
			return nil
		}
		time.Sleep(100 * time.Millisecond)
	}
	return fmt.Errorf("airhand-web did not start listening on %s in time", s.webListen)
}

func (s *Server) stopLocalRelayLocked() {
	if s.relayCmd == nil || s.relayCmd.Process == nil {
		s.relayCmd = nil
		return
	}
	_ = s.relayCmd.Process.Signal(syscall.SIGTERM)
	done := make(chan struct{})
	go func(c *exec.Cmd) {
		_, _ = c.Process.Wait()
		close(done)
	}(s.relayCmd)
	select {
	case <-done:
	case <-time.After(2 * time.Second):
		_ = s.relayCmd.Process.Kill()
	}
	s.relayCmd = nil
}

func (s *Server) handleRelay(w http.ResponseWriter, r *http.Request) {
	switch r.Method {
	case http.MethodGet:
		s.mu.Lock()
		status := s.buildRelayStatusLocked()
		s.mu.Unlock()
		writeJSON(w, http.StatusOK, status)
	case http.MethodPost:
		var req struct {
			Mode              string `json:"mode"`
			Port              int    `json:"port"`
			ExternalHost      string `json:"externalHost"`
			CustomAddress     string `json:"customAddress"`
			CustomFingerprint string `json:"customFingerprint"`
			MaxSessions       int    `json:"maxSessions"`
			MaxFileSize       string `json:"maxFileSize"`
		}
		if err := json.NewDecoder(io.LimitReader(r.Body, 1<<20)).Decode(&req); err != nil {
			writeJSON(w, http.StatusBadRequest, map[string]any{"error": "invalid json payload"})
			return
		}
		if req.Mode != "official" && req.Mode != "local" && req.Mode != "custom" {
			writeJSON(w, http.StatusBadRequest, map[string]any{"error": "invalid relay mode"})
			return
		}
		if req.Mode == "custom" && strings.TrimSpace(req.CustomAddress) == "" {
			writeJSON(w, http.StatusBadRequest, map[string]any{"error": "custom relay address is required"})
			return
		}
		s.mu.Lock()
		s.relayCfg.Mode = req.Mode
		if req.Port >= 1 && req.Port <= 65535 {
			s.relayCfg.Port = req.Port
		}
		s.relayCfg.ExternalHost = strings.TrimSpace(req.ExternalHost)
		s.relayCfg.CustomAddress = strings.TrimSpace(req.CustomAddress)
		s.relayCfg.CustomFingerprint = strings.TrimSpace(req.CustomFingerprint)
		if req.MaxSessions > 0 {
			s.relayCfg.MaxSessions = req.MaxSessions
		}
		if strings.TrimSpace(req.MaxFileSize) != "" {
			s.relayCfg.MaxFileSize = strings.TrimSpace(req.MaxFileSize)
		}
		if err := s.saveRelayConfigLocked(); err != nil {
			s.mu.Unlock()
			writeJSON(w, http.StatusInternalServerError, map[string]any{"error": err.Error()})
			return
		}
		s.relayError = ""
		if s.relayCfg.Mode == "local" {
			if s.relayBin != "" {
				if err := s.startLocalRelayLocked(); err != nil {
					s.relayError = err.Error()
				}
			}
		} else {
			s.stopLocalRelayLocked()
		}
		if s.webBin != "" && s.webListen != "" {
			if err := s.restartWebLocked(); err != nil {
				s.relayError = err.Error()
			}
		}
		status := s.buildRelayStatusLocked()
		s.mu.Unlock()
		writeJSON(w, http.StatusOK, status)
	default:
		http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
	}
}
