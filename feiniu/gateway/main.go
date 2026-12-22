// Lightweight fnOS unified-gateway sidecar for Airhand.
// Listens on app.sock (and optional TCP listen addr for local verification),
// handles /app/airhand prefix stripping, trusts only gateway-injected
// X-Trim-Userid / X-Trim-Isadmin / X-Trim-Username headers, persists per-user
// recent devices privately, manages the 3 relay modes + airhand-server,
// reads cert.pem SHA-256 fingerprint, enumerates host IPs, and proxies
// HTTP/WebSocket traffic to upstream airhand-web.
package main

import (
	"crypto/sha256"
	"crypto/x509"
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
)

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
	wwwDir       string
	proxy        *httputil.ReverseProxy
	allowAnonDev bool

	mu         sync.Mutex
	relayCfg   RelayConfig
	relayCmd   *exec.Cmd
	relayError string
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
		prefix       = flag.String("prefix", "/app/airhand", "fnOS gateway URL prefix to strip")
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

	handler := srv.routes()
	errCh := make(chan error, 2)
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
		_ = os.Chmod(*socketPath, 0o660)
		listeners = append(listeners, ln)
		log.Printf("listening on unix:%s", *socketPath)
		go func() { errCh <- http.Serve(ln, handler) }()
	}

	if *listenAddr != "" {
		ln, err := net.Listen("tcp", *listenAddr)
		if err != nil {
			log.Fatalf("listen tcp %s: %v", *listenAddr, err)
		}
		listeners = append(listeners, ln)
		log.Printf("listening on http://%s", *listenAddr)
		go func() { errCh <- http.Serve(ln, handler) }()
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
	srv.stopLocalRelayLocked()
	srv.mu.Unlock()
	for _, ln := range listeners {
		_ = ln.Close()
	}
	if *socketPath != "" {
		_ = os.Remove(*socketPath)
	}
}

func (s *Server) routes() http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		path := r.URL.Path
		if s.prefix != "" && (path == s.prefix || strings.HasPrefix(path, s.prefix+"/")) {
			stripped := strings.TrimPrefix(path, s.prefix)
			if stripped == "" {
				stripped = "/"
			}
			r2 := r.Clone(r.Context())
			r2.URL.Path = stripped
			r = r2
			path = stripped
		}

		switch path {
		case "/api/fnnas/identity":
			s.handleIdentity(w, r)
		case "/api/fnnas/devices":
			s.handleDevices(w, r)
		case "/api/fnnas/relay":
			s.handleRelay(w, r)
		default:
			if s.wwwDir != "" && (strings.HasPrefix(path, "/assets/") || strings.HasPrefix(path, "/downloads/") || path == "/" || path == "/index.html" || !strings.HasPrefix(path, "/ws") && !strings.HasPrefix(path, "/api/")) {
				fileServer := http.FileServer(http.Dir(s.wwwDir))
				target := filepath.Join(s.wwwDir, filepath.Clean(path))
				if st, err := os.Stat(target); err == nil && !st.IsDir() {
					fileServer.ServeHTTP(w, r)
					return
				}
				if path == "/" || path == "/index.html" || !strings.Contains(filepath.Base(path), ".") {
					http.ServeFile(w, r, filepath.Join(s.wwwDir, "index.html"))
					return
				}
			}
			if s.proxy != nil {
				s.proxy.ServeHTTP(w, r)
				return
			}
			http.NotFound(w, r)
		}
	})
}

func extractIdentity(r *http.Request) Identity {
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

func (s *Server) deviceFilePath(userID string) string {
	sum := sha256.Sum256([]byte("fnos-user:" + userID))
	return filepath.Join(s.dataDir, "devices", hex.EncodeToString(sum[:])+".json")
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
	id := extractIdentity(r)
	userKey := id.UserID
	if userKey == "" {
		if !s.allowAnonDev {
			writeJSON(w, http.StatusUnauthorized, map[string]any{"error": "missing trusted gateway X-Trim-Userid header"})
			return
		}
		userKey = "local-dev-anonymous"
	}
	file := s.deviceFilePath(userKey)

	switch r.Method {
	case http.MethodGet:
		raw, err := os.ReadFile(file)
		if err != nil {
			writeJSON(w, http.StatusOK, map[string]any{"userId": userKey, "devices": []any{}})
			return
		}
		var devices []json.RawMessage
		if err := json.Unmarshal(raw, &devices); err != nil {
			devices = []json.RawMessage{}
		}
		writeJSON(w, http.StatusOK, map[string]any{"userId": userKey, "devices": devices})
	case http.MethodPut:
		var payload struct {
			Devices []json.RawMessage `json:"devices"`
		}
		if err := json.NewDecoder(io.LimitReader(r.Body, 2<<20)).Decode(&payload); err != nil {
			writeJSON(w, http.StatusBadRequest, map[string]any{"error": "invalid json payload"})
			return
		}
		if payload.Devices == nil {
			payload.Devices = []json.RawMessage{}
		}
		data, err := json.MarshalIndent(payload.Devices, "", "  ")
		if err != nil {
			writeJSON(w, http.StatusInternalServerError, map[string]any{"error": err.Error()})
			return
		}
		tmp := file + ".tmp"
		if err := os.WriteFile(tmp, data, 0o600); err != nil {
			writeJSON(w, http.StatusInternalServerError, map[string]any{"error": err.Error()})
			return
		}
		if err := os.Rename(tmp, file); err != nil {
			writeJSON(w, http.StatusInternalServerError, map[string]any{"error": err.Error()})
			return
		}
		writeJSON(w, http.StatusOK, map[string]any{"ok": true, "count": len(payload.Devices)})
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
	args := []string{
		"--listen", "0.0.0.0:" + strconv.Itoa(s.relayCfg.Port),
		"--data-dir", s.relayDataDir,
		"--max-sessions", strconv.Itoa(s.relayCfg.MaxSessions),
		"--max-file-size", s.relayCfg.MaxFileSize,
	}
	cmd := exec.Command(s.relayBin, args...)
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
	time.Sleep(150 * time.Millisecond)
	return nil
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
		status := s.buildRelayStatusLocked()
		s.mu.Unlock()
		writeJSON(w, http.StatusOK, status)
	default:
		http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
	}
}
